//! ContextInspectorDrawer 320px Right Drawer (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.5).

use std::collections::HashSet;
use std::time::Duration;

use crate::components::grok_bot_avatar::{
    GrokBotAvatarProps, GrokPersonaState, render_grok_bot_avatar, render_grok_persona_avatar,
    trigger_grok_avatar_spin,
};
use crate::components::ui::{TextInputController, delete_prev_word, pop_last_char};
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::drawer::bot_computer_inspector::{
    render_bot_agent_and_computer_tab, render_bot_avatar_editor_popover,
    render_bot_computers_subpage, render_bot_config_editor, render_bot_profile_main,
    render_bot_settings_tab, render_openbot_bot_settings_root, render_openbot_bot_subpage,
};
use crate::views::drawer::inspector_panels::{
    render_contact_profile_panel_with_secret_chat, render_members_panel_with_picker,
    render_openbot_channel_settings_root, render_openbot_channel_subpage,
    render_openbot_contact_profile_root, render_settings_and_stats_panel,
    render_settings_and_stats_panel_with_admin, render_shared_media_panel, segmented_active_bg,
    segmented_pill_shadow,
};
use crate::views::drawer::inspector_tabs::*;
use crate::views::drawer::statistics::info_statistics_inner_widget::ChartDataPoint;
use fabushi_ui_specs::contracts::avatar::{BloubExpression, BloubShape};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_contracts::CLASSIC_INITIALS_AVATAR_SHAPE;
use gpui_telegram_proto::{BotComputerProfileDto, ComputerNodeDto, ComputerRunPolicy};

pub const DRAWER_WIDTH: f32 = 320.0;
pub const CONTEXT_INSPECTOR_WIDTH: f32 = DRAWER_WIDTH;
pub const HEADER_HEIGHT: f32 = 54.0;
pub const CONTEXT_INSPECTOR_HEADER_HEIGHT: f32 = HEADER_HEIGHT;
pub const AVATAR_SIZE: f32 = 80.0;
pub const CONTEXT_INSPECTOR_AVATAR_SIZE: f32 = AVATAR_SIZE;
pub const OPENBOT_SIDE_PANEL_DEFAULT_WIDTH: f32 = 360.0;
pub const INSPECTOR_COPIED_FEEDBACK_DURATION_MS: u64 = 2_000;

/// A contact or Fabushi AI Bot eligible to be added to the active group chat from the Inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddMemberCandidate {
    pub user_id: u64,
    pub display_name: String,
    pub username: Option<String>,
    pub initials: String,
    pub avatar_color: u32,
    pub is_bot: bool,
    pub bot_hue: Option<String>,
}

/// Builds a deduplicated list of contacts and Fabushi AI bots not yet present in the active group.
pub fn build_add_member_candidates(
    existing_member_ids: &[u64],
    contacts: &[gpui_telegram_proto::contracts::auth::ContactDto],
    bots: &[gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto],
) -> Vec<AddMemberCandidate> {
    let existing: HashSet<u64> = existing_member_ids.iter().copied().collect();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut out: Vec<AddMemberCandidate> = Vec::new();

    for fb in bots {
        let uid = fb.bot_user_id.max(0) as u64;
        if uid == 0 || existing.contains(&uid) || !seen.insert(uid) {
            continue;
        }
        let uname = fb.username.trim().trim_start_matches('@').to_string();
        let display_name = if fb.display_name.trim().is_empty() {
            if !uname.is_empty() {
                uname.clone()
            } else {
                fb.agent_id.clone()
            }
        } else {
            fb.display_name.trim().to_string()
        };
        let initials = {
            let d = crate::views::app_shell::shell_truth::derive_initials(&display_name);
            if d.is_empty() { "B".to_string() } else { d }
        };
        let hue = if TdesktopThemePalette::is_tinted_bot_hue(&fb.avatar_color) {
            fb.avatar_color.clone()
        } else {
            TdesktopThemePalette::bot_hue_name_for_id(uid).to_string()
        };
        let (fill, _, _) = TdesktopThemePalette::bot_hue_colors(&hue, true);
        out.push(AddMemberCandidate {
            user_id: uid,
            display_name,
            username: (!uname.is_empty()).then_some(uname),
            initials,
            avatar_color: fill,
            is_bot: true,
            bot_hue: Some(hue),
        });
    }

    for c in contacts {
        if c.user_id == 0 || existing.contains(&c.user_id) || !seen.insert(c.user_id) {
            continue;
        }
        let mut full = c.first_name.trim().to_string();
        if let Some(last) = c
            .last_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !full.is_empty() {
                full.push(' ');
            }
            full.push_str(last);
        }
        let uname = c
            .username
            .as_deref()
            .map(|u| u.trim().trim_start_matches('@').to_string())
            .filter(|u| !u.is_empty());
        let display_name = if full.is_empty() {
            uname
                .clone()
                .unwrap_or_else(|| format!("User {}", c.user_id))
        } else {
            full
        };
        let initials = {
            let d = crate::views::app_shell::shell_truth::derive_initials(&display_name);
            if d.is_empty() { "U".to_string() } else { d }
        };
        let hue = TdesktopThemePalette::bot_hue_name_for_id(c.user_id);
        let (fill, _, _) = TdesktopThemePalette::bot_hue_colors(hue, true);
        out.push(AddMemberCandidate {
            user_id: c.user_id,
            display_name,
            username: uname,
            initials,
            avatar_color: fill,
            is_bot: c.is_bot,
            bot_hue: c.is_bot.then(|| hue.to_string()),
        });
    }

    out
}

/// Filters `AddMemberCandidate` rows case-insensitively by display name, `@username`, ID, or bot tag.
pub fn filter_add_member_candidates<'a>(
    candidates: &'a [AddMemberCandidate],
    query: &str,
) -> Vec<&'a AddMemberCandidate> {
    let q = query.trim().trim_start_matches('@').to_ascii_lowercase();
    if q.is_empty() {
        return candidates.iter().collect();
    }
    candidates
        .iter()
        .filter(|c| {
            c.display_name.to_ascii_lowercase().contains(&q)
                || c.username
                    .as_deref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(&q))
                || c.user_id.to_string().contains(&q)
                || (c.is_bot && (q == "bot" || q == "ai"))
        })
        .collect()
}

/// Draft state for the Bot Identity & Avatar edit modal; mutations stay strictly local to the
/// modal until the user clicks Save (`commit_bot_identity_draft`) and are discarded on Cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotAvatarEditorDraft {
    pub bot_id: u64,
    pub shape: BloubShape,
    /// Explicit Head Cases wire token (`"sutra:<id>"` or `"headcase:<id>"`) when selected.
    pub head_case_spec: Option<String>,
    pub style_flat: bool,
    pub expression: BloubExpression,
    /// Empty string means Auto color; otherwise `#rrggbb` or named hue.
    pub color: String,
    /// Custom uploaded image path previewed inside the modal.
    pub custom_photo: Option<String>,
    /// True when the user removed the custom photo or selected a procedural shape/reset/shuffle.
    pub remove_custom_photo: bool,
}

pub struct ContextInspector {
    pub is_open: bool,
    pub active_tab: InspectorTab,
    pub subpage: InspectorSubpage,
    pub profile: ProfileTabModel,
    pub members: MembersTabModel,
    pub shared_media: SharedMediaTabModel,
    pub settings: SettingsTabModel,
    pub media_items: Vec<SharedMediaItem>,
    pub channel_stats: Vec<ChartDataPoint>,
    pub is_secret_chat_active: bool,
    pub secret_chat: Option<SecretChatInspectorSnapshot>,
    pub is_encrypted_group_active: bool,
    pub is_contact_blocked: bool,
    pub pending_media_open: Option<(String, bool)>,
    pub pending_action: Option<InspectorAction>,
    pub pending_leave_chat: bool,
    pub copied_feedback: Option<String>,
    pub copied_feedback_gen: u64,
    pub channel_boost_level: u32,
    pub channel_boosts_current: u32,
    pub channel_boosts_target: u32,
    // M4 Group/Channel Admin Suite snapshot fields
    pub chat_type: u8,
    pub is_forum: bool,
    pub slowmode_seconds: u32,
    pub no_forwards: bool,
    pub default_banned_rights: u32,
    pub linked_chat_id: Option<i64>,
    pub linked_chat_title: Option<String>,
    pub viewer_is_owner: bool,
    pub viewer_is_admin: bool,
    pub viewer_admin_rights: u32,
    pub pending_join_requests_count: usize,
    pub active_invites_count: usize,
    pub my_boosts_count: u32,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub computers: Vec<ComputerNodeDto>,
    pub bot_computer_profile: Option<BotComputerProfileDto>,
    pub ai_models: InspectorAiModelCatalog,
    pub bot_config_focus: BotConfigFocusField,
    pub bot_draft_persona: String,
    pub bot_draft_model: String,
    pub bot_draft_approval_mode: ComputerRunPolicy,
    pub bot_draft_allow_cross_device: bool,
    pub bot_draft_allow_cloud_self_config: bool,
    pub persona_input: Option<Entity<TextInputController>>,
    pub model_input: Option<Entity<TextInputController>>,
    pub active_fabushi_bot: Option<gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto>,
    pub coding_draft_bot_id: i64,
    pub coding_draft_workspace: String,
    pub coding_draft_use_worktree: bool,
    pub coding_draft_permission_mode: gpui_telegram_proto::CodingPermissionMode,
    pub coding_draft_allow_group_members: bool,
    pub coding_draft_model_override: String,
    pub coding_workspace_input: Option<Entity<TextInputController>>,
    pub coding_model_input: Option<Entity<TextInputController>>,
    pub collapsed_sections: HashSet<&'static str>,
    pub avatar_editor_open: bool,
    pub add_member_picker_open: bool,
    pub add_member_search_focused: bool,
    pub add_member_query: String,
    pub add_member_candidates: Vec<AddMemberCandidate>,
    pub add_member_search_input: Option<Entity<TextInputController>>,
    pub pending_add_member_user_id: Option<u64>,
    pub bot_fusion: BotFusionSnapshot,
    pub memory_draft: String,
    pub memory_input: Option<Entity<TextInputController>>,
    // M4 OpenBot Unified SidePanel hosting & embedded Bot/Channel/Contact settings state
    pub embedded_in_side_panel: bool,
    pub openbot_subpage: Option<OpenBotSettingsSubpage>,
    pub pending_openbot_action: Option<OpenBotInspectorAction>,
    pub pending_confirm_guard: Option<OpenBotConfirmGuard>,
    pub openbot_text_focus: Option<OpenBotInspectorTextField>,
    pub openbot_text_input: Option<Entity<TextInputController>>,
    pub bot_draft_name: String,
    pub bot_draft_title: String,
    pub bot_draft_description: String,
    pub bot_autosave: BotIdentityAutosaveState,
    /// Pending `InspectorAction::PatchFabushiBot` flushed right before a peer switch (`PAIR-22`).
    /// Intentionally preserved across `clear_peer_facts()` so `AppShell` can dispatch it reliably.
    pub pending_flushed_bot_patch: Option<InspectorAction>,
    pub bot_avatar_style_flat: bool,
    /// Active style tab in avatar studios (`0` = Prism 3D, `1` = Candy Vinyl).
    pub bot_avatar_category_tab: u8,
    pub bot_avatar_expression: BloubExpression,
    pub bot_avatar_custom_photo: Option<String>,
    pub bot_avatar_editor_draft: Option<BotAvatarEditorDraft>,
    pub bot_chat_bubble_color: Option<String>,
    pub bot_backup_models_auto: bool,
    pub bot_backup_models: Vec<String>,
    pub bot_backup_model_draft: String,
    pub bot_access_level: String,
    pub bot_computer_use: bool,
    pub bot_allow_automation: bool,
    pub bot_allow_autonomous_moments: bool,
    pub bot_proactive_enabled: bool,
    pub bot_proactive_idle_only: bool,
    pub bot_quiet_hours_enabled: bool,
    pub bot_quiet_hours_start_hour: u8,
    pub bot_quiet_hours_end_hour: u8,
    pub bot_quiet_hours_tz: String,
    pub bot_daily_proactive_token_cap: u64,
    pub bot_daily_chat_nudge_cap: u32,
    pub bot_daily_moment_cap: u32,
    pub bot_dreaming_enabled: bool,
    pub bot_additional_folders: Vec<String>,
    pub bot_excluded_folders: Vec<String>,
    pub bot_folder_draft: String,
    pub bot_folder_draft_excluded: bool,
    pub bot_busy_mode: String,
    pub bot_is_busy: bool,
    pub bot_busy_toast_message: Option<String>,
    pub bot_pending_access_level: Option<String>,
    pub bot_data_tables: Vec<(String, usize)>,
    pub published_creations: Vec<BotPublishedCreationSummary>,
    // M4 OpenBot ChannelSettingsPane state
    pub channel_picture_editor_open: bool,
    pub channel_icon_name: Option<String>,
    pub channel_icon_hue: u16,
    pub channel_custom_image: Option<String>,
    pub channel_draft_name: String,
    pub channel_draft_title: String,
    pub channel_draft_instructions: String,
    pub channel_browser_access: ChannelBrowserAccess,
    pub channel_context_isolated: bool,
    pub channel_archived: bool,
    pub channel_provider_supports_compact: bool,
    pub channel_lead_user_id: Option<u64>,
    pub channel_memories: Vec<String>,
    pub channel_memory_draft: String,
    pub channel_folders: Vec<String>,
    pub channel_folder_draft: String,
    pub channel_validation_error: Option<String>,
    /// Authoritative group creator / owner (`群主`) user ID when known.
    pub channel_owner_user_id: Option<u64>,
    /// Current signed-in user ID so group/member cards can mark `(我)` and open My Profile.
    pub viewer_user_id: Option<u64>,
    /// Currently focused member user ID inside group profile / settings (e.g. clicked from header).
    pub selected_group_member_id: Option<u64>,
    // Muse floating assistant profile card & decluttered bot profile tabs
    pub floating_card_mode: bool,
    pub bot_profile_card_tab: u8,
    pub hovered_bot_profile_tab: Option<u8>,
    pub bot_profile_scroll_handle: ScrollHandle,
    pub selected_activity_topic_id: Option<String>,
    pub activity_filter: fabushi_ui_specs::contracts::activity::ActivityFilterKind,
    pub activity_filter_menu_open: bool,
    pub activity_detail_menu_open: bool,
    pub activity_show_all_topics: bool,
    pub floating_card_width_px: f32,
    pub floating_card_height_px: f32,
    pub floating_card_compact: bool,
    pub bot_identity_editing: bool,
    /// True while pointer hovers over the profile hero avatar so the edit pencil badge appears only on hover.
    pub hero_avatar_hovered: bool,
    /// Temporarily hides the card's stationary hero avatar during the opening avatar-flight animation.
    pub floating_hero_avatar_hidden: bool,
    /// Live synchronized snapshot of the built-in `BrowserWorkspace` shown in Bot Profile (`bot资料页`).
    pub synced_browser: crate::views::drawer::inspector_tabs::SyncedBrowserProfileSnapshot,
    /// Projected L1 `MiniAppUiSchema` sections from installed `.fapp` `contextInspector` contributions.
    pub fapp_inspector_sections:
        Vec<crate::components::bots::fapp_host::ProjectedContextInspectorSection>,
    /// Pending `.fapp` `app_id` requested to open from the Context Inspector `Apps` section.
    pub pending_fapp_open_app_id: Option<String>,
    /// Pending `(app_id, action_id)` triggered by a widget button inside the Context Inspector `Apps` section.
    pub pending_fapp_widget_action: Option<(String, String)>,
}

impl ContextInspector {
    pub fn new() -> Self {
        Self {
            is_open: false,
            active_tab: InspectorTab::Profile,
            subpage: InspectorSubpage::Main,
            profile: Self::empty_profile(),
            members: Self::empty_members(),
            shared_media: Self::empty_media(),
            settings: Self::empty_settings(),
            media_items: Vec::new(),
            channel_stats: Vec::new(),
            is_secret_chat_active: false,
            secret_chat: None,
            is_encrypted_group_active: false,
            is_contact_blocked: false,
            pending_media_open: None,
            pending_action: None,
            pending_leave_chat: false,
            copied_feedback: None,
            copied_feedback_gen: 0,
            channel_boost_level: 0,
            channel_boosts_current: 0,
            channel_boosts_target: 30,
            chat_type: 0,
            is_forum: false,
            slowmode_seconds: 0,
            no_forwards: false,
            default_banned_rights: 0,
            linked_chat_id: None,
            linked_chat_title: None,
            viewer_is_owner: false,
            viewer_is_admin: false,
            viewer_admin_rights: 0,
            pending_join_requests_count: 0,
            active_invites_count: 0,
            my_boosts_count: 0,
            palette: TdesktopThemePalette::default(),
            language_id: "en".to_string(),
            computers: Vec::new(),
            bot_computer_profile: None,
            ai_models: InspectorAiModelCatalog::default(),
            bot_config_focus: BotConfigFocusField::None,
            bot_draft_persona: String::new(),
            bot_draft_model: String::new(),
            bot_draft_approval_mode: ComputerRunPolicy::AskEveryTime,
            bot_draft_allow_cross_device: true,
            bot_draft_allow_cloud_self_config: true,
            persona_input: None,
            model_input: None,
            active_fabushi_bot: None,
            coding_draft_bot_id: 0,
            coding_draft_workspace: String::new(),
            coding_draft_use_worktree: false,
            coding_draft_permission_mode: gpui_telegram_proto::CodingPermissionMode::Ask,
            coding_draft_allow_group_members: false,
            coding_draft_model_override: String::new(),
            coding_workspace_input: None,
            coding_model_input: None,
            collapsed_sections: HashSet::new(),
            avatar_editor_open: false,
            add_member_picker_open: false,
            add_member_search_focused: false,
            add_member_query: String::new(),
            add_member_candidates: Vec::new(),
            add_member_search_input: None,
            pending_add_member_user_id: None,
            bot_fusion: BotFusionSnapshot::default(),
            memory_draft: String::new(),
            memory_input: None,
            embedded_in_side_panel: false,
            openbot_subpage: None,
            pending_openbot_action: None,
            pending_confirm_guard: None,
            openbot_text_focus: None,
            openbot_text_input: None,
            bot_draft_name: String::new(),
            bot_draft_title: String::new(),
            bot_draft_description: String::new(),
            bot_autosave: BotIdentityAutosaveState::default(),
            pending_flushed_bot_patch: None,
            bot_avatar_style_flat: false,
            bot_avatar_category_tab: 0,
            bot_avatar_expression: BloubExpression::Neutre,
            bot_avatar_custom_photo: None,
            bot_avatar_editor_draft: None,
            bot_chat_bubble_color: None,
            bot_backup_models_auto: true,
            bot_backup_models: Vec::new(),
            bot_backup_model_draft: String::new(),
            bot_access_level: "ask".to_string(),
            bot_computer_use: true,
            bot_allow_automation: true,
            bot_allow_autonomous_moments: true,
            bot_proactive_enabled: true,
            bot_proactive_idle_only: true,
            bot_quiet_hours_enabled: true,
            bot_quiet_hours_start_hour: 23,
            bot_quiet_hours_end_hour: 8,
            bot_quiet_hours_tz: "UTC".to_string(),
            bot_daily_proactive_token_cap: 30_000,
            bot_daily_chat_nudge_cap: 4,
            bot_daily_moment_cap: 3,
            bot_dreaming_enabled: true,
            bot_additional_folders: Vec::new(),
            bot_excluded_folders: Vec::new(),
            bot_folder_draft: String::new(),
            bot_folder_draft_excluded: false,
            bot_busy_mode: "steer".to_string(),
            bot_is_busy: false,
            bot_busy_toast_message: None,
            bot_pending_access_level: None,
            bot_data_tables: Vec::new(),
            published_creations: Vec::new(),
            channel_picture_editor_open: false,
            channel_icon_name: None,
            channel_icon_hue: 215,
            channel_custom_image: None,
            channel_draft_name: String::new(),
            channel_draft_title: String::new(),
            channel_draft_instructions: String::new(),
            channel_browser_access: ChannelBrowserAccess::Everyone,
            channel_context_isolated: false,
            channel_archived: false,
            channel_provider_supports_compact: true,
            channel_lead_user_id: None,
            channel_memories: Vec::new(),
            channel_memory_draft: String::new(),
            channel_folders: Vec::new(),
            channel_folder_draft: String::new(),
            channel_validation_error: None,
            channel_owner_user_id: None,
            viewer_user_id: None,
            selected_group_member_id: None,
            floating_card_mode: false,
            bot_profile_card_tab: 0,
            hovered_bot_profile_tab: None,
            bot_profile_scroll_handle: ScrollHandle::new(),
            selected_activity_topic_id: None,
            activity_filter: fabushi_ui_specs::contracts::activity::ActivityFilterKind::All,
            activity_filter_menu_open: false,
            activity_detail_menu_open: false,
            activity_show_all_topics: false,
            floating_card_width_px:
                crate::views::app_shell::shell_bot_fusion::PROFILE_CARD_DEFAULT_WIDTH_PX,
            floating_card_height_px:
                crate::views::app_shell::shell_bot_fusion::PROFILE_CARD_MAX_HEIGHT_PX,
            floating_card_compact: false,
            bot_identity_editing: false,
            hero_avatar_hovered: false,
            floating_hero_avatar_hidden: false,
            synced_browser:
                crate::views::drawer::inspector_tabs::SyncedBrowserProfileSnapshot::default(),
            fapp_inspector_sections: Vec::new(),
            pending_fapp_open_app_id: None,
            pending_fapp_widget_action: None,
        }
    }

    /// Updates the Context Inspector `Apps` sections contributed by installed `.fapp` packages.
    pub fn set_fapp_inspector_sections(
        &mut self,
        sections: Vec<crate::components::bots::fapp_host::ProjectedContextInspectorSection>,
    ) {
        self.fapp_inspector_sections = sections;
    }

    pub fn take_pending_fapp_open_app_id(&mut self) -> Option<String> {
        self.pending_fapp_open_app_id.take()
    }

    pub fn take_pending_fapp_widget_action(&mut self) -> Option<(String, String)> {
        self.pending_fapp_widget_action.take()
    }

    /// Updates the live built-in browser snapshot displayed inside Bot Profile (`bot资料页`).
    pub fn sync_browser_snapshot(
        &mut self,
        snapshot: crate::views::drawer::inspector_tabs::SyncedBrowserProfileSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.synced_browser = snapshot;
        cx.notify();
    }

    pub fn new_demo() -> Self {
        let mut s = Self::new();
        s.is_open = true;
        s.channel_boost_level = 8;
        s.profile = ProfileTabModel {
            name: "Alice Smith".into(),
            username: "@alice_smith".into(),
            phone: "+1 (555) 019-2834".into(),
            bio: "Rust & Systems engineer. Building Fabushi Desktop GPUI client.".into(),
            status: "online".into(),
            avatar_initials: "AS".into(),
            avatar_color: 0x2AABEE,
            avatar_path: None,
            facts: Vec::new(),
            is_notifications_enabled: true,
            is_bot: false,
            peer_user_id: Some(1),
            bot_id: 0,
            bot_persona_prompt: String::new(),
            bot_commands: Vec::new(),
            miniapp_title: None,
            miniapp_url: None,
            in_attach_menu: false,
            bot_mau_count: 0,
            bot_has_main_app: false,
            bot_privacy_policy_url: String::new(),
            bot_has_settings: false,
            bot_can_join_groups: false,
            is_viewer_owner: false,
            is_verified: false,
            is_blocked: false,
        };
        s.members.members = vec![
            MemberItem {
                id: 1,
                name: "Alice Smith".into(),
                initials: "AS".into(),
                color: 0x2AABEE,
                role: "Owner".into(),
                is_online: true,
                ..Default::default()
            },
            MemberItem {
                id: 2,
                name: "Bob Builder".into(),
                initials: "BB".into(),
                color: 0x9B59B6,
                role: "Admin".into(),
                is_online: false,
                ..Default::default()
            },
        ];
        s.settings.e2ee_fingerprint =
            gpui_telegram_client::compute_safety_number_emojis(&[0x11u8; 32], &[0x22u8; 32]);
        s.channel_boosts_current = 24;
        s
    }

    /// Synchronizes live Secret Chat or Encrypted Group cryptographic state into the Inspector.
    pub fn sync_secret_chat_state(
        &mut self,
        snapshot: Option<SecretChatInspectorSnapshot>,
        encrypted_group: bool,
        lang: &str,
    ) {
        self.is_encrypted_group_active = encrypted_group;
        match snapshot {
            Some(snap) => {
                self.is_secret_chat_active = snap.state != "destroyed";
                self.settings.e2ee_fingerprint = if snap.state == "ready" || snap.state == "rekeyed"
                {
                    snap.safety_emojis.clone()
                } else {
                    String::new()
                };
                if snap.ttl_seconds > 0 {
                    self.settings.auto_delete_period =
                        crate::views::app_shell::shell_e2ee::format_secret_chat_ttl_label(
                            snap.ttl_seconds,
                            lang,
                        );
                }
                self.secret_chat = Some(snap);
            }
            None => {
                self.is_secret_chat_active = false;
                self.settings.e2ee_fingerprint.clear();
                self.secret_chat = None;
            }
        }
    }

    fn empty_profile() -> ProfileTabModel {
        ProfileTabModel {
            name: String::new(),
            username: String::new(),
            phone: String::new(),
            bio: String::new(),
            status: String::new(),
            avatar_initials: String::new(),
            avatar_color: 0,
            avatar_path: None,
            facts: Vec::new(),
            is_notifications_enabled: true,
            is_bot: false,
            peer_user_id: None,
            bot_id: 0,
            bot_persona_prompt: String::new(),
            bot_commands: Vec::new(),
            miniapp_title: None,
            miniapp_url: None,
            in_attach_menu: false,
            bot_mau_count: 0,
            bot_has_main_app: false,
            bot_privacy_policy_url: String::new(),
            bot_has_settings: false,
            bot_can_join_groups: false,
            is_viewer_owner: false,
            is_verified: false,
            is_blocked: false,
        }
    }
    fn empty_members() -> MembersTabModel {
        MembersTabModel {
            members: Vec::new(),
            search_query: String::new(),
            invite_link: String::new(),
            is_group_or_channel: false,
        }
    }
    fn empty_media() -> SharedMediaTabModel {
        SharedMediaTabModel {
            active_subtab: SharedMediaSubTab::Media,
            media_count: 0,
            media_items: Vec::new(),
            files: Vec::new(),
            links: Vec::new(),
            voice_notes: Vec::new(),
            music_items: Vec::new(),
            remote_items_by_tab: std::collections::HashMap::new(),
            next_offset_by_tab: std::collections::HashMap::new(),
            has_more_by_tab: std::collections::HashMap::new(),
            loading_tab: None,
        }
    }
    fn empty_settings() -> SettingsTabModel {
        SettingsTabModel {
            e2ee_fingerprint: String::new(),
            auto_delete_period: "Off".into(),
            notification_sound: "Default (Aurora)".into(),
        }
    }

    pub fn clear_peer_facts(&mut self) {
        self.active_tab = InspectorTab::Profile;
        self.profile = Self::empty_profile();
        self.members = Self::empty_members();
        self.shared_media = Self::empty_media();
        self.settings = Self::empty_settings();
        self.media_items.clear();
        self.channel_stats.clear();
        self.channel_boost_level = 0;
        self.channel_boosts_current = 0;
        self.channel_boosts_target = 30;
        self.chat_type = 0;
        self.is_forum = false;
        self.slowmode_seconds = 0;
        self.no_forwards = false;
        self.default_banned_rights = 0;
        self.linked_chat_id = None;
        self.linked_chat_title = None;
        self.viewer_is_owner = false;
        self.viewer_is_admin = false;
        self.viewer_admin_rights = 0;
        self.channel_owner_user_id = None;
        self.selected_group_member_id = None;
        self.pending_join_requests_count = 0;
        self.active_invites_count = 0;
        self.my_boosts_count = 0;
        self.is_secret_chat_active = false;
        self.secret_chat = None;
        self.is_encrypted_group_active = false;
        self.is_contact_blocked = false;
        self.pending_media_open = None;
        self.pending_action = None;
        self.pending_leave_chat = false;
        self.clear_copied_feedback();
        self.subpage = InspectorSubpage::Main;
        self.bot_computer_profile = None;
        self.bot_config_focus = BotConfigFocusField::None;
        self.bot_draft_persona.clear();
        self.bot_draft_model.clear();
        self.bot_draft_approval_mode = ComputerRunPolicy::AskEveryTime;
        self.bot_draft_allow_cross_device = true;
        self.bot_draft_allow_cloud_self_config = true;
        self.active_fabushi_bot = None;
        self.coding_draft_bot_id = 0;
        self.coding_draft_workspace.clear();
        self.coding_draft_use_worktree = false;
        self.coding_draft_permission_mode = gpui_telegram_proto::CodingPermissionMode::Ask;
        self.coding_draft_allow_group_members = false;
        self.coding_draft_model_override.clear();
        self.collapsed_sections.clear();
        self.avatar_editor_open = false;
        self.bot_profile_card_tab = 0;
        self.hovered_bot_profile_tab = None;
        self.bot_profile_scroll_handle
            .set_offset(point(px(0.0), px(0.0)));
        self.selected_activity_topic_id = None;
        self.activity_filter = fabushi_ui_specs::contracts::activity::ActivityFilterKind::All;
        self.activity_filter_menu_open = false;
        self.activity_detail_menu_open = false;
        self.activity_show_all_topics = false;
        self.bot_identity_editing = false;
        self.hero_avatar_hovered = false;
        self.floating_hero_avatar_hidden = false;
        self.add_member_picker_open = false;
        self.add_member_search_focused = false;
        self.add_member_query.clear();
        self.add_member_candidates.clear();
        self.pending_add_member_user_id = None;
        self.openbot_subpage = None;
        self.pending_openbot_action = None;
        self.pending_confirm_guard = None;
        self.openbot_text_focus = None;
        self.bot_draft_name.clear();
        self.bot_draft_title.clear();
        self.bot_draft_description.clear();
        self.bot_avatar_style_flat = false;
        self.bot_avatar_category_tab = 0;
        self.bot_avatar_expression = BloubExpression::Neutre;
        self.bot_avatar_custom_photo = None;
        self.bot_avatar_editor_draft = None;
        self.bot_chat_bubble_color = None;
        self.bot_backup_models_auto = true;
        self.bot_backup_models.clear();
        self.bot_backup_model_draft.clear();
        self.bot_access_level = "ask".to_string();
        self.bot_computer_use = true;
        self.bot_allow_automation = true;
        self.bot_allow_autonomous_moments = true;
        self.bot_proactive_enabled = true;
        self.bot_proactive_idle_only = true;
        self.bot_quiet_hours_enabled = true;
        self.bot_quiet_hours_start_hour = 23;
        self.bot_quiet_hours_end_hour = 8;
        self.bot_quiet_hours_tz = "UTC".to_string();
        self.bot_daily_proactive_token_cap = 30_000;
        self.bot_daily_chat_nudge_cap = 4;
        self.bot_daily_moment_cap = 3;
        self.bot_dreaming_enabled = true;
        self.bot_additional_folders.clear();
        self.bot_excluded_folders.clear();
        self.bot_folder_draft.clear();
        self.bot_folder_draft_excluded = false;
        self.bot_busy_mode = "steer".to_string();
        self.bot_data_tables.clear();
        self.published_creations.clear();
        self.channel_picture_editor_open = false;
        self.channel_icon_name = None;
        self.channel_icon_hue = 215;
        self.channel_custom_image = None;
        self.channel_draft_name.clear();
        self.channel_draft_title.clear();
        self.channel_draft_instructions.clear();
        self.channel_browser_access = ChannelBrowserAccess::Everyone;
        self.channel_context_isolated = false;
        self.channel_archived = false;
        self.channel_lead_user_id = None;
        self.channel_memories.clear();
        self.channel_memory_draft.clear();
        self.channel_folders.clear();
        self.channel_folder_draft.clear();
        self.channel_validation_error = None;
    }

    pub fn open_add_member_picker(&mut self, candidates: Vec<AddMemberCandidate>) {
        self.add_member_candidates = candidates;
        self.add_member_query.clear();
        self.add_member_picker_open = true;
        self.add_member_search_focused = true;
        self.active_tab = InspectorTab::Members;
    }

    pub fn close_add_member_picker(&mut self) {
        self.add_member_picker_open = false;
        self.add_member_search_focused = false;
        self.add_member_query.clear();
    }

    pub fn remove_add_member_candidate(&mut self, user_id: u64) {
        self.add_member_candidates.retain(|c| c.user_id != user_id);
    }

    /// Queues an add-member request for the active group and notifies `AppShell` via `InspectorAction::OpenAddMember`.
    pub fn request_add_member_to_active_group(&mut self, user_id: u64) {
        self.pending_add_member_user_id = Some(user_id);
        self.pending_action = Some(InspectorAction::OpenAddMember);
    }

    pub fn take_pending_add_member_user_id(&mut self) -> Option<u64> {
        self.pending_add_member_user_id.take()
    }

    pub fn is_section_collapsed(&self, key: &'static str) -> bool {
        self.collapsed_sections.contains(key)
    }

    pub fn toggle_section(&mut self, key: &'static str) {
        if !self.collapsed_sections.remove(key) {
            self.collapsed_sections.insert(key);
        }
    }

    pub fn clear_peer(&mut self) {
        self.is_open = false;
        self.active_tab = InspectorTab::Profile;
        self.clear_peer_facts();
    }
    pub fn configure_for_cloud_workspace(&mut self, _server_url: &str) {
        self.clear_peer();
        self.clear_ai_models();
        self.computers.clear();
        self.bot_fusion = BotFusionSnapshot::default();
        self.memory_draft.clear();
        self.bot_autosave = BotIdentityAutosaveState::default();
        self.pending_flushed_bot_patch = None;
        self.bot_is_busy = false;
        self.bot_busy_toast_message = None;
        self.bot_pending_access_level = None;
        self.persona_input = None;
        self.model_input = None;
        self.coding_workspace_input = None;
        self.coding_model_input = None;
        self.add_member_search_input = None;
        self.memory_input = None;
        self.openbot_text_input = None;
    }
    pub fn sync_ai_models(&mut self, catalog: InspectorAiModelCatalog) {
        self.ai_models = catalog;
    }
    pub fn clear_ai_models(&mut self) {
        self.ai_models = InspectorAiModelCatalog::default();
    }
    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }
    pub fn set_language(&mut self, lang: impl Into<String>) {
        self.language_id = lang.into();
    }
    pub fn take_action(&mut self) -> Option<InspectorAction> {
        self.pending_action.take()
    }
    pub fn take_openbot_action(&mut self) -> Option<OpenBotInspectorAction> {
        self.pending_openbot_action.take()
    }
    pub fn take_pending_leave_chat(&mut self) -> bool {
        std::mem::take(&mut self.pending_leave_chat)
    }

    pub fn sync_published_creations(&mut self, creations: Vec<BotPublishedCreationSummary>) {
        self.published_creations = creations;
    }

    /// Closes transient popovers/confirm guards owned by the embedded OpenBot inspector.
    pub fn close_openbot_popovers(&mut self) -> bool {
        let mut closed = false;
        if self.avatar_editor_open {
            self.close_bot_identity_avatar_editor();
            closed = true;
        }
        if self.channel_picture_editor_open {
            self.channel_picture_editor_open = false;
            closed = true;
        }
        if self.pending_confirm_guard.is_some() {
            self.pending_confirm_guard = None;
            closed = true;
        }
        if self.add_member_picker_open {
            self.close_add_member_picker();
            closed = true;
        }
        if self.activity_detail_menu_open {
            self.activity_detail_menu_open = false;
            closed = true;
        }
        if self.activity_filter_menu_open {
            self.activity_filter_menu_open = false;
            closed = true;
        }
        closed
    }

    pub fn navigate_back_subpage(&mut self) -> bool {
        if self.openbot_subpage.is_some() {
            self.openbot_subpage = None;
            self.selected_activity_topic_id = None;
            self.activity_detail_menu_open = false;
            self.pending_confirm_guard = None;
            self.openbot_text_focus = None;
            self.bot_config_focus = BotConfigFocusField::None;
            return true;
        }
        if self.subpage != InspectorSubpage::Main {
            self.subpage = InspectorSubpage::Main;
            self.bot_config_focus = BotConfigFocusField::None;
            self.pending_action = Some(InspectorAction::CloseBotComputersSubpage);
            return true;
        }
        false
    }

    pub fn focus_openbot_text_field(
        &mut self,
        field: OpenBotInspectorTextField,
        cx: &mut Context<Self>,
    ) {
        self.ensure_bot_inputs(cx);
        self.bot_config_focus = BotConfigFocusField::None;
        self.add_member_search_focused = false;
        self.openbot_text_focus = Some(field);
        if let Some(ref ctrl) = self.openbot_text_input {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        cx.notify();
    }

    pub fn openbot_input_preedit(&self, cx: &App) -> Option<String> {
        self.openbot_text_input
            .as_ref()
            .and_then(|c| c.read(cx).ime_preedit.clone())
    }

    /// Builds a fresh `BotAvatarEditorDraft` seeded from the currently saved `active_fabushi_bot`,
    /// resolving strictly into Fabushi Prism 3D (`prism:*`) or Fabushi Candy Vinyl (`candy:*`).
    pub fn resolve_saved_bot_avatar_draft(&self) -> Option<BotAvatarEditorDraft> {
        use crate::components::avatar::{
            ResolvedFabushiAvatarStyle, resolve_live_fabushi_avatar_style,
        };
        use fabushi_ui_specs::avatar::{CandyColorId, PrismColorId};

        let fab = self.active_fabushi_bot.as_ref()?;
        let bot_id = fab.bot_user_id.max(0) as u64;
        let parsed = crate::components::avatar::parse_fabushi_avatar_spec(
            &fab.avatar_shape,
            &fab.avatar_color,
        );
        let seed_base = if fab.agent_id.trim().is_empty() {
            format!("bot-{bot_id}")
        } else {
            fab.agent_id.clone()
        };
        let shape = parsed.shape.unwrap_or_else(|| {
            fabushi_ui_specs::contracts::avatar::bloub_avatar_profile(
                &seed_base,
                parsed.hue,
                parsed.color_hex.as_deref(),
            )
            .shape
        });
        let resolved =
            resolve_live_fabushi_avatar_style(&fab.avatar_shape, &fab.avatar_color, &seed_base);
        let (is_candy, wire_spec, color) = match resolved {
            ResolvedFabushiAvatarStyle::Prism(ps, _) => {
                let col = if PrismColorId::parse(&fab.avatar_color).is_some() {
                    fab.avatar_color.trim().to_ascii_lowercase()
                } else {
                    String::new()
                };
                (false, ps.wire_id().to_string(), col)
            }
            ResolvedFabushiAvatarStyle::Candy(cs, _) => {
                let col = if CandyColorId::parse(&fab.avatar_color).is_some() {
                    fab.avatar_color.trim().to_ascii_lowercase()
                } else {
                    String::new()
                };
                (true, cs.candy_wire_id().to_string(), col)
            }
        };
        let expression = parsed.expression.unwrap_or(BloubExpression::Neutre);
        let custom_photo = self
            .bot_avatar_custom_photo
            .clone()
            .or_else(|| self.profile.avatar_path.clone());
        Some(BotAvatarEditorDraft {
            bot_id,
            shape,
            head_case_spec: Some(wire_spec),
            style_flat: is_candy,
            expression,
            color,
            custom_photo,
            remove_custom_photo: false,
        })
    }

    fn ensure_bot_avatar_editor_draft_mut(&mut self) -> Option<&mut BotAvatarEditorDraft> {
        if self.bot_avatar_editor_draft.is_none() {
            self.bot_avatar_editor_draft = self.resolve_saved_bot_avatar_draft();
        }
        self.bot_avatar_editor_draft.as_mut()
    }

    /// Switches the modal draft between Fabushi Prism 3D (`false`, `prism:*`) and
    /// Fabushi Candy Vinyl (`true`, `candy:*`), preserving the chosen 3D sculpted object.
    pub fn set_bot_avatar_draft_style_flat(&mut self, candy_mode: bool) {
        use fabushi_ui_specs::avatar::{
            CandyColorId, PrismColorId, PrismShapeId, parse_candy_shape_wire,
        };
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            let cur_obj = draft
                .head_case_spec
                .as_deref()
                .and_then(|s| parse_candy_shape_wire(s).or_else(|| PrismShapeId::parse(s)))
                .unwrap_or(PrismShapeId::Bell);
            draft.style_flat = candy_mode;
            if candy_mode {
                draft.head_case_spec = Some(cur_obj.candy_wire_id().to_string());
                if CandyColorId::parse(&draft.color).is_none() {
                    draft.color.clear();
                }
            } else {
                draft.head_case_spec = Some(cur_obj.wire_id().to_string());
                if PrismColorId::parse(&draft.color).is_none() {
                    draft.color.clear();
                }
            }
        }
    }

    /// Updates only the modal draft's explicit wire spec (`prism:*` or `candy:*`).
    pub fn set_bot_avatar_draft_head_case(&mut self, spec: impl Into<String>) {
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            let spec_str = spec.into();
            let lower = spec_str.trim().to_ascii_lowercase();
            draft.style_flat = lower == "candy" || lower.starts_with("candy:");
            draft.head_case_spec = Some(spec_str);
            draft.custom_photo = None;
            draft.remove_custom_photo = true;
        }
    }

    /// Updates only the modal draft's shape (does not persist until Save).
    pub fn set_bot_avatar_draft_shape(&mut self, shape: BloubShape) {
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            draft.shape = shape;
            draft.head_case_spec = None;
            draft.custom_photo = None;
            draft.remove_custom_photo = true;
        }
    }

    /// Updates only the modal draft's resting expression (does not persist until Save).
    pub fn set_bot_avatar_draft_expression(&mut self, expression: BloubExpression) {
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            draft.expression = expression;
        }
    }

    /// Updates only the modal draft's color (`""` for Auto, Prism/Candy colorway ID, `#rrggbb`, or named hue).
    pub fn set_bot_avatar_draft_color(&mut self, color: impl Into<String>) {
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            draft.color = color.into();
        }
    }

    /// Removes the custom photo only inside the modal draft (does not persist until Save).
    pub fn remove_bot_avatar_draft_custom_photo(&mut self) {
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            draft.custom_photo = None;
            draft.remove_custom_photo = true;
        }
    }

    /// Resets the modal draft to default Fabushi Prism (`prism:bell` + `prism_rainbow`).
    pub fn reset_bot_avatar_draft(&mut self) {
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            draft.style_flat = false;
            draft.shape = BloubShape::Cercle;
            draft.head_case_spec = Some("prism:bell".to_string());
            draft.expression = BloubExpression::Neutre;
            draft.color = "prism_rainbow".to_string();
            draft.custom_photo = None;
            draft.remove_custom_photo = true;
        }
    }

    /// Shuffles the modal draft's shape, expression, and color (does not persist until Save).
    pub fn shuffle_bot_avatar_draft(
        &mut self,
        shape: BloubShape,
        expression: BloubExpression,
        color: impl Into<String>,
    ) {
        if let Some(draft) = self.ensure_bot_avatar_editor_draft_mut() {
            draft.shape = shape;
            draft.head_case_spec = None;
            draft.expression = expression;
            draft.color = color.into();
            draft.custom_photo = None;
            draft.remove_custom_photo = true;
        }
    }

    fn seed_bot_text_drafts_from_saved(&mut self) {
        if let Some(ref fab) = self.active_fabushi_bot {
            self.bot_draft_name = if !fab.display_name.trim().is_empty() {
                fab.display_name.clone()
            } else {
                self.profile.name.clone()
            };
            self.bot_draft_title = fab.title.clone();
            self.bot_draft_description = if !fab.description.trim().is_empty() {
                fab.description.clone()
            } else {
                self.profile.bio.clone()
            };
        } else {
            self.bot_draft_name = self.profile.name.clone();
            self.bot_draft_title.clear();
            self.bot_draft_description = self.profile.bio.clone();
        }
    }

    /// Opens the Dot-style centered Bot Avatar & Name edit modal and focuses the Name pill input.
    pub fn open_bot_identity_avatar_editor(&mut self, cx: &mut Context<Self>) {
        self.seed_bot_text_drafts_from_saved();
        self.bot_avatar_editor_draft = self.resolve_saved_bot_avatar_draft();
        self.bot_autosave.save_error = None;
        self.bot_autosave.dirty = false;
        self.avatar_editor_open = true;
        self.bot_identity_editing = true;
        self.hero_avatar_hovered = false;
        self.focus_openbot_text_field(OpenBotInspectorTextField::BotName, cx);
    }

    /// Closes the Dot-style Bot Avatar & Name edit modal without dismissing the profile panel,
    /// discarding any unsaved avatar or text draft changes.
    pub fn close_bot_identity_avatar_editor(&mut self) {
        self.avatar_editor_open = false;
        self.bot_identity_editing = false;
        self.bot_avatar_editor_draft = None;
        self.seed_bot_text_drafts_from_saved();
        self.bot_autosave.save_error = None;
        self.bot_autosave.dirty = false;
        if matches!(
            self.openbot_text_focus,
            Some(
                OpenBotInspectorTextField::BotName
                    | OpenBotInspectorTextField::BotTitle
                    | OpenBotInspectorTextField::BotDescription
            )
        ) {
            self.openbot_text_focus = None;
        }
    }

    /// Commits edited Bot identity & avatar draft fields (`name`, `title`, `description`,
    /// `avatar_shape`, `avatar_color`) atomically via `PatchFabushiBot`.
    pub fn commit_bot_identity_draft(&mut self) -> bool {
        let name = self.bot_draft_name.trim().to_string();
        let title = self.bot_draft_title.trim().to_string();
        let desc = self.bot_draft_description.trim().to_string();
        let editing_name = self.openbot_text_focus == Some(OpenBotInspectorTextField::BotName);
        if editing_name || !name.is_empty() {
            if let Err(err) = validate_bot_profile_name(&name) {
                self.bot_autosave.save_error = Some(err.to_string());
                return false;
            }
        }
        self.openbot_text_focus = None;
        self.bot_autosave.save_error = None;
        self.bot_autosave.dirty = false;

        let avatar_draft = self.bot_avatar_editor_draft.take();
        let (avatar_shape, avatar_color) = if let Some(ref draft) = avatar_draft {
            use fabushi_ui_specs::avatar::{PrismShapeId, parse_candy_shape_wire};
            let resolved_obj = draft
                .head_case_spec
                .as_deref()
                .and_then(|s| parse_candy_shape_wire(s).or_else(|| PrismShapeId::parse(s)))
                .unwrap_or_else(|| PrismShapeId::from_bloub_shape(draft.shape));
            let shape_spec = if draft.style_flat {
                resolved_obj.candy_wire_id().to_string()
            } else {
                resolved_obj.wire_id().to_string()
            };
            let color_spec = draft.color.trim().to_string();
            self.bot_avatar_style_flat = draft.style_flat;
            self.bot_avatar_expression = draft.expression;
            if draft.remove_custom_photo {
                self.bot_avatar_custom_photo = None;
                self.profile.avatar_path = None;
            }
            (Some(shape_spec), Some(color_spec))
        } else {
            (None, None)
        };

        if let Some(ref mut fab) = self.active_fabushi_bot {
            let bot_id = fab.bot_user_id.max(0) as u64;
            if bot_id > 0 {
                if !name.is_empty() {
                    self.profile.name = name.clone();
                    fab.display_name = name.clone();
                }
                fab.title = title.clone();
                fab.description = desc.clone();
                self.profile.bio = desc.clone();
                if let Some(ref shape) = avatar_shape {
                    fab.avatar_shape = shape.clone();
                }
                if let Some(ref color) = avatar_color {
                    fab.avatar_color = color.clone();
                }
                self.pending_action = Some(InspectorAction::PatchFabushiBot {
                    bot_id,
                    req: gpui_telegram_proto::miniapp_contracts::PatchFabushiBotRequest {
                        display_name: (!name.is_empty()).then_some(name),
                        title: Some(title),
                        description: Some(desc),
                        avatar_shape,
                        avatar_color,
                        ..Default::default()
                    },
                });
                return true;
            }
        }
        if !name.is_empty() || !desc.is_empty() {
            self.pending_action = Some(InspectorAction::OpenEditPeer);
            return true;
        }
        false
    }

    /// Returns `true` while the inspected bot is actively running a turn (`UI-F16-03`).
    pub fn is_bot_busy(&self) -> bool {
        self.bot_is_busy
            || self.active_fabushi_bot.as_ref().is_some_and(|b| {
                matches!(
                    b.execution_state.trim().to_ascii_lowercase().as_str(),
                    "thinking" | "working" | "running" | "streaming"
                )
            })
    }

    /// Attempts to start a new chat session from Bot Settings; blocks with a busy toast while busy (`UI-F16-03`).
    pub fn try_start_new_chat_from_settings(&mut self) -> NewChatFromSettingsOutcome {
        if self.is_bot_busy() {
            let msg = "Agent is currently busy; wait for the active turn to finish before starting a new chat.";
            self.bot_busy_toast_message = Some(msg.to_string());
            NewChatFromSettingsOutcome {
                new_chat_busy_toast: true,
                chat_reset: false,
                toast_message: Some(msg),
            }
        } else {
            self.bot_busy_toast_message = None;
            self.pending_confirm_guard = Some(OpenBotConfirmGuard::BotNewSession);
            NewChatFromSettingsOutcome {
                new_chat_busy_toast: false,
                chat_reset: true,
                toast_message: None,
            }
        }
    }

    /// Attempts to arm Delete History confirmation from Bot Settings; disabled while the agent is busy (`UI-F16-03`).
    pub fn try_delete_bot_history_from_settings(&mut self) -> bool {
        if self.is_bot_busy() {
            self.bot_busy_toast_message =
                Some("Cannot delete chat history while the agent is busy.".to_string());
            false
        } else {
            self.bot_busy_toast_message = None;
            self.pending_confirm_guard = Some(OpenBotConfirmGuard::BotDeleteHistory);
            true
        }
    }

    /// Returns `true` iff transitioning from `current` to `next` widens permissions (`workspace < ask < full`).
    pub fn requires_permission_confirm(current: &str, next: &str) -> bool {
        fn rank(level: &str) -> u8 {
            match level.trim().to_ascii_lowercase().as_str() {
                "workspace" | "strict" => 0,
                "ask" => 1,
                "full" | "autonomous" => 2,
                _ => 1,
            }
        }
        rank(next) > rank(current)
    }

    /// Requests changing the bot's access level; widening requires explicit confirmation while narrowing/same applies immediately.
    /// Returns `true` if a confirmation dialog is required before applying.
    pub fn request_bot_access_level_change(&mut self, next: &str) -> bool {
        let normalized = match next.trim().to_ascii_lowercase().as_str() {
            "full" | "autonomous" => "full",
            "workspace" | "strict" => "workspace",
            _ => "ask",
        };
        if Self::requires_permission_confirm(&self.bot_access_level, normalized) {
            self.bot_pending_access_level = Some(normalized.to_string());
            self.pending_confirm_guard = Some(OpenBotConfirmGuard::WidenPermissionsFull);
            true
        } else {
            self.bot_access_level = normalized.to_string();
            self.bot_pending_access_level = None;
            self.pending_confirm_guard = None;
            self.pending_openbot_action = Some(OpenBotInspectorAction::SetBotPermissions {
                access: normalized.to_string(),
                computer_use: self.bot_computer_use,
                allow_automation: self.bot_allow_automation,
            });
            false
        }
    }

    /// Commits a pending permission-widening change after user confirmation.
    pub fn confirm_pending_access_level_change(&mut self) {
        let target = self
            .bot_pending_access_level
            .take()
            .unwrap_or_else(|| "full".to_string());
        self.bot_access_level = target.clone();
        self.pending_confirm_guard = None;
        self.pending_openbot_action = Some(OpenBotInspectorAction::SetBotPermissions {
            access: target,
            computer_use: self.bot_computer_use,
            allow_automation: self.bot_allow_automation,
        });
    }

    /// Commits edited Group/Channel Name, Title & Instructions via `OpenBotInspectorAction::UpdateChatInfo`.
    /// Reverts blank names on blur to `self.profile.name` and enforces UTF-16 limits
    /// (`<= CHANNEL_NAME_MAX_LEN = 80`, `<= CHANNEL_INSTRUCTIONS_MAX_LEN = 2000`, `UI-F17-01`).
    pub fn commit_channel_identity_draft(&mut self) -> bool {
        if self.channel_archived {
            return false;
        }
        let name = self.channel_draft_name.trim().to_string();
        let title = self.channel_draft_title.trim().to_string();
        let instructions = self.channel_draft_instructions.trim().to_string();
        self.openbot_text_focus = None;
        if name.is_empty() {
            self.channel_draft_name = self.profile.name.clone();
            let err = "Channel name cannot be blank".to_string();
            self.channel_validation_error = Some(err.clone());
            self.bot_autosave.save_error = Some(err);
            return false;
        }
        let name_u16 = name.encode_utf16().count();
        if name_u16 > crate::views::openbot::channel_editor::CHANNEL_NAME_MAX_LEN {
            let err = format!(
                "Channel name exceeds maximum limit of {} characters ({name_u16}).",
                crate::views::openbot::channel_editor::CHANNEL_NAME_MAX_LEN
            );
            self.channel_validation_error = Some(err.clone());
            self.bot_autosave.save_error = Some(err);
            return false;
        }
        let instr_u16 = instructions.encode_utf16().count();
        if instr_u16 > crate::views::openbot::channel_editor::CHANNEL_INSTRUCTIONS_MAX_LEN {
            let err = format!(
                "Channel instructions exceed maximum limit of {} characters ({instr_u16}).",
                crate::views::openbot::channel_editor::CHANNEL_INSTRUCTIONS_MAX_LEN
            );
            self.channel_validation_error = Some(err.clone());
            self.bot_autosave.save_error = Some(err);
            return false;
        }
        self.channel_validation_error = None;
        self.bot_autosave.save_error = None;
        let about = if !title.is_empty() && !instructions.is_empty() {
            format!("{title}\n{instructions}")
        } else if !instructions.is_empty() {
            instructions
        } else {
            title
        };
        self.profile.name = name.clone();
        self.profile.bio = about.clone();
        self.channel_draft_name = name.clone();
        self.pending_openbot_action =
            Some(OpenBotInspectorAction::UpdateChatInfo { title: name, about });
        true
    }

    /// Hydrates all bot runtime permissions, backup models, folders, busy mode, and persona
    /// override from durable [`fabushi_harness::security::BotRuntimePolicy`] into the inspector UI.
    pub fn apply_bot_runtime_policy(
        &mut self,
        policy: &fabushi_harness::security::BotRuntimePolicy,
    ) {
        self.bot_access_level = policy.access_level.as_ui_code().to_string();
        self.bot_computer_use = policy.computer_use;
        self.bot_allow_automation = policy.allow_local_scripts;
        self.bot_allow_autonomous_moments = policy.allow_autonomous_moments;
        self.bot_proactive_enabled = policy.proactive_enabled;
        self.bot_proactive_idle_only = policy.proactive_idle_only;
        self.bot_quiet_hours_enabled = policy.quiet_hours_enabled;
        self.bot_quiet_hours_start_hour = policy.quiet_hours_start_hour;
        self.bot_quiet_hours_end_hour = policy.quiet_hours_end_hour;
        self.bot_quiet_hours_tz = policy.quiet_hours_tz.clone();
        self.bot_daily_proactive_token_cap = policy.daily_proactive_token_cap;
        self.bot_daily_chat_nudge_cap = policy.daily_chat_nudge_cap;
        self.bot_daily_moment_cap = policy.daily_moment_cap;
        self.bot_dreaming_enabled = policy.dreaming_enabled;
        self.bot_backup_models_auto = policy.backup_models_auto;
        self.bot_backup_models = policy.backup_models.clone();
        self.bot_additional_folders = policy.additional_folders.clone();
        self.bot_excluded_folders = policy.excluded_folders.clone();
        self.bot_busy_mode = policy.busy_mode.clone();
        if let Some(ref persona) = policy.persona_override {
            let trimmed = persona.trim();
            if !trimmed.is_empty() && self.subpage != InspectorSubpage::BotConfigEditor {
                self.bot_draft_persona = trimmed.to_string();
            }
        }
    }

    pub fn emit_bot_proactive_policy_action(&mut self) {
        self.pending_openbot_action = Some(OpenBotInspectorAction::UpdateBotProactivePolicy {
            proactive_enabled: self.bot_proactive_enabled,
            proactive_idle_only: self.bot_proactive_idle_only,
            quiet_hours_enabled: self.bot_quiet_hours_enabled,
            quiet_hours_start_hour: self.bot_quiet_hours_start_hour,
            quiet_hours_end_hour: self.bot_quiet_hours_end_hour,
            daily_proactive_token_cap: self.bot_daily_proactive_token_cap,
            daily_chat_nudge_cap: self.bot_daily_chat_nudge_cap,
            daily_moment_cap: self.bot_daily_moment_cap,
            dreaming_enabled: self.bot_dreaming_enabled,
        });
    }

    pub fn add_bot_backup_model_from_draft(&mut self) -> bool {
        let model = self.bot_backup_model_draft.trim().to_string();
        if model.is_empty() || self.bot_backup_models.len() >= 8 {
            return false;
        }
        if !self
            .bot_backup_models
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&model))
        {
            self.bot_backup_models.push(model);
        }
        self.bot_backup_model_draft.clear();
        self.openbot_text_focus = None;
        self.pending_openbot_action = Some(OpenBotInspectorAction::SetBotBackupModels {
            auto_failover: self.bot_backup_models_auto,
            models: self.bot_backup_models.clone(),
        });
        true
    }

    pub fn add_bot_folder_from_draft(&mut self) -> bool {
        let path = self.bot_folder_draft.trim().to_string();
        if path.is_empty() {
            return false;
        }
        let target = if self.bot_folder_draft_excluded {
            &mut self.bot_excluded_folders
        } else {
            &mut self.bot_additional_folders
        };
        if target.len() >= 8 {
            return false;
        }
        if !target.iter().any(|p| p == &path) {
            target.push(path);
        }
        self.bot_folder_draft.clear();
        self.openbot_text_focus = None;
        self.pending_openbot_action = Some(OpenBotInspectorAction::SetBotFolders {
            additional_folders: self.bot_additional_folders.clone(),
            excluded_folders: self.bot_excluded_folders.clone(),
        });
        true
    }

    pub fn add_channel_memory_from_draft(&mut self) -> bool {
        if self.channel_archived {
            return false;
        }
        let text = self.channel_memory_draft.trim().to_string();
        if text.is_empty() || self.channel_memories.len() >= 32 {
            return false;
        }
        self.channel_memories.insert(0, text);
        self.channel_memory_draft.clear();
        self.openbot_text_focus = None;
        true
    }

    pub fn add_channel_folder_from_draft(&mut self) -> bool {
        if self.channel_archived {
            return false;
        }
        let path = self.channel_folder_draft.trim().to_string();
        if path.is_empty() || self.channel_folders.len() >= 8 {
            return false;
        }
        if !self.channel_folders.iter().any(|p| p == &path) {
            self.channel_folders.push(path);
        }
        self.channel_folder_draft.clear();
        self.openbot_text_focus = None;
        true
    }

    pub fn clear_copied_feedback(&mut self) {
        self.copied_feedback_gen = self.copied_feedback_gen.wrapping_add(1);
        self.copied_feedback = None;
    }

    pub fn show_copied_feedback(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.show_copied_feedback_with_duration(
            msg,
            Duration::from_millis(INSPECTOR_COPIED_FEEDBACK_DURATION_MS),
            cx,
        );
    }

    pub fn show_copied_feedback_with_duration(
        &mut self,
        msg: impl Into<String>,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        let generation = self.copied_feedback_gen.wrapping_add(1);
        self.copied_feedback_gen = generation;
        self.copied_feedback = Some(msg.into());
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor().timer(duration).await;
            let _ = weak.update(app, |this, cx| {
                if this.copied_feedback_gen == generation {
                    this.copied_feedback = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
    /// Flushes any dirty bot identity edits (`name` / `bio`) to the outgoing `active_agent_id`
    /// BEFORE switching peers (Bot -> Group, Bot -> Human, or Bot A -> Bot B), queuing a
    /// `PatchFabushiBot` action that survives `clear_peer_facts()` (`PAIR-22`).
    pub fn flush_dirty_bot_identity_before_peer_switch(
        &mut self,
        next_id: impl Into<String>,
        next_name: impl Into<String>,
        next_bio: impl Into<String>,
    ) -> Option<InspectorAction> {
        let prev_bot_id = self
            .active_fabushi_bot
            .as_ref()
            .map(|b| b.bot_user_id.max(0) as u64)
            .filter(|&id| id > 0)
            .or_else(|| (self.profile.bot_id > 0).then_some(self.profile.bot_id))
            .unwrap_or(0);
        let flushed = self
            .bot_autosave
            .flush_before_agent_switch(next_id, next_name, next_bio);
        if flushed && prev_bot_id > 0 {
            let act = InspectorAction::PatchFabushiBot {
                bot_id: prev_bot_id,
                req: gpui_telegram_proto::miniapp_contracts::PatchFabushiBotRequest {
                    display_name: self
                        .bot_autosave
                        .last_flushed_name
                        .clone()
                        .filter(|s| !s.trim().is_empty()),
                    description: self.bot_autosave.last_flushed_bio.clone(),
                    ..Default::default()
                },
            };
            self.pending_flushed_bot_patch = Some(act.clone());
            Some(act)
        } else {
            None
        }
    }

    /// Drains any queued `PatchFabushiBot` produced during a peer-switch flush (`PAIR-22`).
    pub fn take_pending_flushed_bot_patch(&mut self) -> Option<InspectorAction> {
        self.pending_flushed_bot_patch.take()
    }

    /// Queues `OpenBotInspectorAction::OpenPublishedCreation` for the creation at `index` (`PAIR-23`).
    pub fn open_published_creation_at(&mut self, index: usize) -> Option<OpenBotInspectorAction> {
        let item = self.published_creations.get(index)?;
        let act = OpenBotInspectorAction::OpenPublishedCreation {
            creation_id: item.creation_id.clone(),
            kind_code: item.kind_code,
        };
        self.pending_openbot_action = Some(act.clone());
        Some(act)
    }

    /// Maps the currently armed inline `OpenBotConfirmGuard` into the canonical OpenBot
    /// `ConfirmDialogState` (`460px`, cancel-first on destructive actions) (`PAIR-24`).
    pub fn active_confirm_dialog_state(
        &self,
    ) -> Option<crate::views::boxes::modal_theme::ConfirmDialogState> {
        self.pending_confirm_guard.as_ref().map(|guard| {
            crate::views::boxes::modal_theme::ConfirmDialogState::open_dialog(
                guard.is_destructive(),
            )
        })
    }

    pub fn set_active_fabushi_bot(
        &mut self,
        bot: Option<gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto>,
    ) {
        let editing_coding = self.subpage == InspectorSubpage::Main
            && matches!(
                self.bot_config_focus,
                BotConfigFocusField::CodingWorkspace | BotConfigFocusField::CodingModel
            );
        if let Some(ref b) = bot {
            let next_id = if !b.agent_id.trim().is_empty() {
                b.agent_id.clone()
            } else {
                format!("bot-{}", b.bot_user_id)
            };
            let next_name = if b.display_name.trim().is_empty() {
                self.profile.name.clone()
            } else {
                b.display_name.clone()
            };
            let next_bio = if b.description.trim().is_empty() {
                self.profile.bio.clone()
            } else {
                b.description.clone()
            };
            let _ = self.flush_dirty_bot_identity_before_peer_switch(
                next_id,
                next_name.clone(),
                next_bio.clone(),
            );
            let same_modal_bot = self.avatar_editor_open
                && self
                    .bot_avatar_editor_draft
                    .as_ref()
                    .is_some_and(|d| d.bot_id == b.bot_user_id.max(0) as u64);
            let parsed_avatar = crate::components::avatar::parse_fabushi_avatar_spec(
                &b.avatar_shape,
                &b.avatar_color,
            );
            let avatar_seed = if b.agent_id.trim().is_empty() {
                format!("bot-{}", b.bot_user_id.max(0))
            } else {
                b.agent_id.clone()
            };
            let resolved_style = crate::components::avatar::resolve_live_fabushi_avatar_style(
                &b.avatar_shape,
                &b.avatar_color,
                &avatar_seed,
            );
            self.active_fabushi_bot = bot.clone();
            self.bot_avatar_style_flat = matches!(
                resolved_style,
                crate::components::avatar::ResolvedFabushiAvatarStyle::Candy(_, _)
            );
            if !same_modal_bot {
                self.bot_avatar_category_tab = 0;
            }
            self.bot_avatar_expression =
                parsed_avatar.expression.unwrap_or(BloubExpression::Neutre);
            if !b.display_name.trim().is_empty() {
                let canonical = b.display_name.trim();
                self.profile.name = canonical.to_string();
                let init = crate::views::app_shell::shell_truth::derive_initials(canonical);
                if !init.is_empty() {
                    self.profile.avatar_initials = init;
                }
            }
            if !same_modal_bot {
                if self.openbot_text_focus != Some(OpenBotInspectorTextField::BotName) {
                    self.bot_draft_name = next_name;
                }
                if self.openbot_text_focus != Some(OpenBotInspectorTextField::BotTitle) {
                    self.bot_draft_title = b.title.clone();
                }
                if self.openbot_text_focus != Some(OpenBotInspectorTextField::BotDescription) {
                    self.bot_draft_description = next_bio;
                }
                if self.avatar_editor_open {
                    self.bot_avatar_editor_draft = self.resolve_saved_bot_avatar_draft();
                } else {
                    self.bot_avatar_editor_draft = None;
                }
            }
            self.bot_access_level = match b.approval_mode.trim().to_ascii_lowercase().as_str() {
                "autonomous" | "full" => "full".to_string(),
                "strict" | "workspace" => "workspace".to_string(),
                _ => "ask".to_string(),
            };
            if let Some(ref cfg) = b.coding_agent {
                if self.coding_draft_bot_id != b.bot_user_id || !editing_coding {
                    self.coding_draft_bot_id = b.bot_user_id;
                    self.coding_draft_workspace = cfg.workspace_path.clone();
                    self.coding_draft_use_worktree = cfg.use_worktree;
                    self.coding_draft_permission_mode = cfg.permission_mode;
                    self.coding_draft_allow_group_members = cfg.allow_group_members;
                    self.coding_draft_model_override =
                        cfg.model_override.clone().unwrap_or_default();
                }
                return;
            }
        } else {
            if self.bot_autosave.dirty {
                let next_name = self.profile.name.clone();
                let next_bio = self.profile.bio.clone();
                let _ = self.flush_dirty_bot_identity_before_peer_switch("", next_name, next_bio);
            }
            self.active_fabushi_bot = None;
            self.bot_avatar_editor_draft = None;
        }
        self.coding_draft_bot_id = 0;
    }

    /// Commits the current Coding Agent inspector draft fields into `InspectorAction::PatchFabushiBot`.
    pub fn save_coding_agent_config_action(&mut self) -> bool {
        let Some(ref fab) = self.active_fabushi_bot else {
            return false;
        };
        let Some(mut next_cfg) = fab.coding_agent.clone() else {
            return false;
        };
        let target_bot_id = fab.bot_user_id.max(0) as u64;
        if target_bot_id == 0 {
            return false;
        }
        self.bot_config_focus = BotConfigFocusField::None;
        let ws = self.coding_draft_workspace.trim().to_string();
        if !ws.is_empty() {
            next_cfg.workspace_path = ws;
        }
        next_cfg.use_worktree = self.coding_draft_use_worktree;
        next_cfg.permission_mode = self.coding_draft_permission_mode;
        next_cfg.allow_group_members = self.coding_draft_allow_group_members;
        let model_trimmed = self.coding_draft_model_override.trim().to_string();
        next_cfg.model_override = (!model_trimmed.is_empty()).then_some(model_trimmed);
        let preferred_model = next_cfg.model_override.clone();
        self.pending_action = Some(InspectorAction::PatchFabushiBot {
            bot_id: target_bot_id,
            req: gpui_telegram_proto::miniapp_contracts::PatchFabushiBotRequest {
                preferred_model,
                coding_agent: Some(next_cfg),
                ..Default::default()
            },
        });
        true
    }
    pub fn set_tab(&mut self, tab: InspectorTab) {
        self.active_tab = tab;
    }
    pub fn toggle_open(&mut self) {
        if self.is_open {
            self.close();
        } else {
            self.open();
        }
    }
    pub fn open(&mut self) {
        self.is_open = true;
    }
    pub fn close(&mut self) {
        self.is_open = false;
        self.floating_card_mode = false;
        self.close_bot_identity_avatar_editor();
        self.hero_avatar_hovered = false;
        self.hovered_bot_profile_tab = None;
        self.bot_profile_scroll_handle
            .set_offset(point(px(0.0), px(0.0)));
        self.floating_hero_avatar_hidden = false;
        self.pending_leave_chat = false;
        self.selected_group_member_id = None;
        self.selected_activity_topic_id = None;
        self.activity_filter_menu_open = false;
        self.activity_detail_menu_open = false;
        if self.openbot_subpage == Some(OpenBotSettingsSubpage::ActivityDetail) {
            self.openbot_subpage = None;
        }
        self.clear_copied_feedback();
    }
    pub fn set_auto_delete_period(&mut self, period: impl Into<String>) {
        self.settings.auto_delete_period = period.into();
    }

    pub fn set_peer(&mut self, name: &str, subtitle: &str, initials: &str, color: u32) {
        if name.trim().is_empty() {
            self.clear_peer();
            return;
        }
        let same = !self.profile.name.is_empty()
            && self.profile.name == name
            && self.profile.avatar_initials == initials
            && self.profile.avatar_color == color;
        if !same {
            self.bot_autosave.flush_before_agent_switch(
                format!("peer:{name}"),
                name.to_string(),
                subtitle.to_string(),
            );
            self.clear_peer_facts();
        }
        self.profile.name = name.to_string();
        self.profile.bio = subtitle.to_string();
        self.profile.avatar_initials = initials.to_string();
        self.profile.avatar_color = color;
        if self.openbot_text_focus != Some(OpenBotInspectorTextField::ChannelName)
            && self.channel_draft_name.is_empty()
        {
            self.channel_draft_name = name.to_string();
        }
        if self.openbot_text_focus != Some(OpenBotInspectorTextField::ChannelInstructions)
            && self.channel_draft_instructions.is_empty()
        {
            self.channel_draft_instructions = subtitle.to_string();
        }
        if self.openbot_text_focus != Some(OpenBotInspectorTextField::BotName)
            && self.bot_draft_name.is_empty()
        {
            self.bot_draft_name = name.to_string();
        }
        if self.openbot_text_focus != Some(OpenBotInspectorTextField::BotDescription)
            && self.bot_draft_description.is_empty()
        {
            self.bot_draft_description = subtitle.to_string();
        }
    }

    pub fn sync_profile_details(
        &mut self,
        username: String,
        phone: String,
        status: String,
        avatar_path: Option<String>,
        facts: Vec<(String, String)>,
    ) {
        self.profile.username = username;
        self.profile.phone = phone;
        self.profile.status = status;
        self.profile.avatar_path = avatar_path;
        self.profile.facts = facts;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_bot_details(
        &mut self,
        is_bot: bool,
        bot_id: u64,
        persona_prompt: String,
        commands: Vec<(String, String)>,
        miniapp_title: Option<String>,
        miniapp_url: Option<String>,
        in_attach_menu: bool,
    ) {
        self.profile.is_bot = is_bot;
        self.profile.bot_id = bot_id;
        self.profile.bot_persona_prompt = persona_prompt;
        self.profile.bot_commands = commands;
        self.profile.miniapp_title = miniapp_title;
        self.profile.miniapp_url = miniapp_url;
        self.profile.in_attach_menu = in_attach_menu;
        if !is_bot {
            self.profile.bot_mau_count = 0;
            self.profile.bot_has_main_app = false;
            self.profile.bot_privacy_policy_url.clear();
            self.profile.bot_has_settings = false;
            self.profile.bot_can_join_groups = false;
            self.profile.is_viewer_owner = false;
            self.profile.is_verified = false;
            self.profile.is_blocked = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_bot_profile_extra(
        &mut self,
        mau_count: i64,
        has_main_app: bool,
        privacy_policy_url: String,
        has_settings: bool,
        can_join_groups: bool,
        is_viewer_owner: bool,
        is_verified: bool,
        is_blocked: bool,
    ) {
        self.profile.bot_mau_count = mau_count;
        self.profile.bot_has_main_app = has_main_app;
        self.profile.bot_privacy_policy_url = privacy_policy_url;
        self.profile.bot_has_settings = has_settings;
        self.profile.bot_can_join_groups = can_join_groups;
        self.profile.is_viewer_owner = is_viewer_owner;
        self.profile.is_verified = is_verified;
        self.profile.is_blocked = is_blocked;
        self.is_contact_blocked = is_blocked;
    }

    pub fn sync_shared_content(
        &mut self,
        media: Vec<SharedMediaItem>,
        files: Vec<SharedFileItem>,
        links: Vec<SharedLinkItem>,
        voice_notes: Vec<SharedVoiceItem>,
        music_items: Vec<SharedFileItem>,
    ) {
        self.shared_media.media_count = media.len() as u32;
        self.media_items = media.clone();
        self.shared_media.media_items = media;
        self.shared_media.files = files;
        self.shared_media.links = links;
        self.shared_media.voice_notes = voice_notes;
        self.shared_media.music_items = music_items;
    }

    pub fn sync_shared_media_page(
        &mut self,
        page: gpui_telegram_client::net::m2_dtos::SharedMediaPageDto,
        append: bool,
    ) {
        let key = page.media_type.clone();
        if self.shared_media.loading_tab.as_deref() == Some(key.as_str()) {
            self.shared_media.loading_tab = None;
        }
        self.shared_media
            .next_offset_by_tab
            .insert(key.clone(), page.next_offset_id);
        self.shared_media
            .has_more_by_tab
            .insert(key.clone(), page.has_more);
        if append {
            let entry = self
                .shared_media
                .remote_items_by_tab
                .entry(key)
                .or_default();
            for item in page.items {
                if !entry.iter().any(|existing| {
                    existing.message_id == item.message_id && existing.chat_id == item.chat_id
                }) {
                    entry.push(item);
                }
            }
        } else {
            self.shared_media
                .remote_items_by_tab
                .insert(key, page.items);
        }
    }

    pub fn sync_admin_chat_details(
        &mut self,
        details: &gpui_telegram_client::net::http_client::ChatDetails,
        viewer_user_id: u64,
        linked_title: Option<String>,
    ) {
        self.chat_type = details.chat_type;
        self.is_forum = details.is_forum;
        self.slowmode_seconds = details.slowmode_seconds;
        self.no_forwards = details.no_forwards;
        self.default_banned_rights = details.default_banned_rights;
        self.linked_chat_id = details.linked_chat_id.filter(|&id| id > 0);
        self.linked_chat_title = linked_title;
        if details.boost_level > 0 || details.boost_count > 0 {
            self.channel_boost_level = details.boost_level;
            self.channel_boosts_current = details.boost_count;
        }
        if viewer_user_id > 0 {
            self.viewer_user_id = Some(viewer_user_id);
        }
        if details.creator_id > 0 {
            self.channel_owner_user_id = Some(details.creator_id);
        }
        let is_owner = details.creator_id > 0 && details.creator_id == viewer_user_id;
        let viewer_mem = self.members.members.iter().find(|m| m.id == viewer_user_id);
        let role_lower = viewer_mem
            .map(|m| m.role.to_ascii_lowercase())
            .unwrap_or_default();
        self.viewer_is_owner = is_owner || role_lower == "owner" || role_lower == "creator";
        self.viewer_admin_rights = viewer_mem.map(|m| m.admin_rights).unwrap_or(0);
        self.viewer_is_admin =
            self.viewer_is_owner || role_lower == "admin" || self.viewer_admin_rights != 0;
    }

    /// Resolves the authoritative group owner (`群主`) member entry from `channel_owner_user_id`
    /// or explicit `owner`/`creator`/`群主` role, falling back to the first human member.
    pub fn resolved_group_owner(&self) -> Option<&MemberItem> {
        if let Some(owner_id) = self.channel_owner_user_id {
            if let Some(m) = self.members.members.iter().find(|m| m.id == owner_id) {
                return Some(m);
            }
        }
        self.members
            .members
            .iter()
            .find(|m| {
                m.role.eq_ignore_ascii_case("owner")
                    || m.role.eq_ignore_ascii_case("creator")
                    || m.role == "群主"
            })
            .or_else(|| self.members.members.iter().find(|m| !m.is_bot))
            .or_else(|| self.members.members.first())
    }

    pub fn sync_members(
        &mut self,
        members: Vec<MemberItem>,
        invite_link: String,
        is_group_or_channel: bool,
    ) {
        let explicit_owner = members
            .iter()
            .find(|m| {
                m.role.eq_ignore_ascii_case("owner")
                    || m.role.eq_ignore_ascii_case("creator")
                    || m.role == "群主"
            })
            .map(|m| m.id);
        if let Some(owner_id) = explicit_owner {
            self.channel_owner_user_id = Some(owner_id);
        } else if self.channel_owner_user_id.is_some_and(|oid| {
            !members.is_empty() && !members.iter().any(|m| m.id == oid)
        }) {
            self.channel_owner_user_id = members.iter().find(|m| !m.is_bot).map(|m| m.id);
        }

        let explicit_lead = members
            .iter()
            .find(|m| m.role.eq_ignore_ascii_case("lead") || m.role == "主理人")
            .map(|m| m.id);
        if let Some(lead_id) = explicit_lead {
            self.channel_lead_user_id = Some(lead_id);
        } else if self.channel_lead_user_id.is_none()
            || !members
                .iter()
                .any(|m| Some(m.id) == self.channel_lead_user_id)
        {
            self.channel_lead_user_id = members
                .iter()
                .find(|m| m.is_bot)
                .or_else(|| {
                    members.iter().find(|m| {
                        m.role.eq_ignore_ascii_case("owner")
                            || m.role.eq_ignore_ascii_case("admin")
                            || m.role == "群主"
                    })
                })
                .or_else(|| members.first())
                .map(|m| m.id);
        }
        self.members.members = members;
        self.members.invite_link = invite_link;
        self.members.is_group_or_channel = is_group_or_channel;
    }

    pub fn sync_channel_statistics(
        &mut self,
        boost_level: u32,
        current: u32,
        target: u32,
        bars: Vec<ChartDataPoint>,
    ) {
        self.channel_boost_level = boost_level;
        self.channel_boosts_current = current;
        self.channel_boosts_target = target;
        self.channel_stats = bars;
    }

    pub fn ensure_bot_inputs(&mut self, cx: &mut Context<Self>) {
        if self.persona_input.is_none() {
            self.persona_input = Some(cx.new(|_| TextInputController::new()));
        }
        if self.model_input.is_none() {
            self.model_input = Some(cx.new(|_| TextInputController::new()));
        }
        if self.coding_workspace_input.is_none() {
            self.coding_workspace_input = Some(cx.new(|_| TextInputController::new()));
        }
        if self.coding_model_input.is_none() {
            self.coding_model_input = Some(cx.new(|_| TextInputController::new()));
        }
        if self.add_member_search_input.is_none() {
            self.add_member_search_input = Some(cx.new(|_| TextInputController::new()));
        }
        if self.memory_input.is_none() {
            self.memory_input = Some(cx.new(|_| TextInputController::new()));
        }
        if self.openbot_text_input.is_none() {
            self.openbot_text_input = Some(cx.new(|_| TextInputController::new()));
        }
    }

    /// Synchronizes the live Native Bot Fusion snapshot (Memory, Skills, MCP, Routines, Workflows, Queue).
    pub fn set_bot_fusion_snapshot(&mut self, snap: BotFusionSnapshot) {
        let same_agent = !snap.fabushi_agent_id.is_empty()
            && self.bot_fusion.fabushi_agent_id == snap.fabushi_agent_id;
        if !same_agent {
            self.memory_draft.clear();
            if self.bot_config_focus == BotConfigFocusField::MemoryDraft {
                self.bot_config_focus = BotConfigFocusField::None;
            }
        }
        if let Some(ref mut fab) = self.active_fabushi_bot {
            if !snap.fabushi_agent_id.is_empty() && fab.agent_id == snap.fabushi_agent_id {
                fab.memory_entries_count = snap.memories.len();
                fab.skills_count = snap.skills.iter().filter(|s| s.enabled).count();
            }
        }
        self.bot_fusion = snap;
    }

    /// Emits `InspectorAction::AddBotMemory` when `memory_draft` is non-empty and resets the draft.
    pub fn submit_memory_draft(&mut self) -> bool {
        let text = self.memory_draft.trim().to_string();
        if text.is_empty() {
            return false;
        }
        self.memory_draft.clear();
        self.bot_config_focus = BotConfigFocusField::None;
        self.pending_action = Some(InspectorAction::AddBotMemory(text));
        true
    }

    pub fn sync_computers(&mut self, computers: Vec<ComputerNodeDto>) {
        self.computers = computers;
    }

    /// Resolves the bot's explicit per-bot preferred model override (empty/`None` means follow Settings).
    pub fn effective_bot_preferred_model(&self) -> Option<String> {
        if let Some(ref p) = self.bot_computer_profile {
            let trimmed = p.preferred_model.trim();
            if !trimmed.is_empty() {
                return (!InspectorAiModelCatalog::is_placeholder_model(trimmed))
                    .then(|| trimmed.to_string());
            }
            // Non-zero updated_at_ms means the profile was explicitly saved with an empty override
            // ("Follow Settings"), so do not resurrect a stale value from a cached summary.
            if p.updated_at_ms > 0 {
                return None;
            }
        }
        self.active_fabushi_bot
            .as_ref()
            .map(|b| b.preferred_model.trim())
            .filter(|s| !InspectorAiModelCatalog::is_placeholder_model(s))
            .map(ToString::to_string)
    }

    pub fn sync_bot_computer_profile(&mut self, profile: Option<BotComputerProfileDto>) {
        let same_bot = self
            .bot_computer_profile
            .as_ref()
            .zip(profile.as_ref())
            .is_some_and(|(a, b)| a.bot_id == b.bot_id);
        let editing_now = self.subpage == InspectorSubpage::BotConfigEditor && same_bot;
        self.bot_computer_profile = profile.clone();
        if !editing_now {
            if let Some(p) = profile {
                self.bot_draft_persona = p.persona_prompt;
                self.bot_draft_model = self.effective_bot_preferred_model().unwrap_or_default();
                self.bot_draft_approval_mode = p.approval_mode;
                self.bot_computer_use =
                    p.approval_mode != gpui_telegram_proto::ComputerRunPolicy::Disabled;
                self.bot_draft_allow_cross_device = p.allow_cross_device_control;
                self.bot_draft_allow_cloud_self_config = p.allow_cloud_self_config;
            } else {
                self.bot_draft_persona = self.profile.bot_persona_prompt.clone();
                self.bot_draft_model = self.effective_bot_preferred_model().unwrap_or_default();
            }
        }
    }

    pub fn open_bot_config_editor(&mut self, cx: &mut Context<Self>) {
        self.ensure_bot_inputs(cx);
        if let Some(ref ctrl) = self.persona_input {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(ref ctrl) = self.model_input {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(ref p) = self.bot_computer_profile {
            self.bot_draft_persona = p.persona_prompt.clone();
            self.bot_draft_model = self.effective_bot_preferred_model().unwrap_or_default();
            self.bot_draft_approval_mode = p.approval_mode;
            self.bot_draft_allow_cross_device = p.allow_cross_device_control;
            self.bot_draft_allow_cloud_self_config = p.allow_cloud_self_config;
        } else {
            self.bot_draft_persona = self.profile.bot_persona_prompt.clone();
            self.bot_draft_model = self.effective_bot_preferred_model().unwrap_or_default();
        }
        self.subpage = InspectorSubpage::BotConfigEditor;
        self.bot_config_focus = BotConfigFocusField::Persona;
        cx.notify();
    }

    pub fn is_add_member_search_active(&self) -> bool {
        self.is_open
            && !self.profile.is_bot
            && (self.active_tab == InspectorTab::Members || self.embedded_in_side_panel)
            && self.add_member_picker_open
            && self.add_member_search_focused
    }

    pub fn is_bot_input_active(&self) -> bool {
        if self.is_add_member_search_active() {
            return true;
        }
        if self.is_open && self.openbot_text_focus.is_some() {
            return true;
        }
        self.is_open
            && matches!(
                self.active_tab,
                InspectorTab::Profile | InspectorTab::Members
            )
            && self.profile.is_bot
            && ((self.subpage == InspectorSubpage::BotConfigEditor
                && matches!(
                    self.bot_config_focus,
                    BotConfigFocusField::Persona | BotConfigFocusField::Model
                ))
                || ((self.subpage == InspectorSubpage::Main
                    || self.openbot_subpage == Some(OpenBotSettingsSubpage::Memories))
                    && matches!(
                        self.bot_config_focus,
                        BotConfigFocusField::CodingWorkspace
                            | BotConfigFocusField::CodingModel
                            | BotConfigFocusField::MemoryDraft
                    )))
    }

    fn active_bot_controller(&self) -> Option<&Entity<TextInputController>> {
        if self.is_add_member_search_active() {
            return self.add_member_search_input.as_ref();
        }
        if self.openbot_text_focus.is_some() {
            return self.openbot_text_input.as_ref();
        }
        match self.bot_config_focus {
            BotConfigFocusField::Persona => self.persona_input.as_ref(),
            BotConfigFocusField::Model => self.model_input.as_ref(),
            BotConfigFocusField::CodingWorkspace => self.coding_workspace_input.as_ref(),
            BotConfigFocusField::CodingModel => self.coding_model_input.as_ref(),
            BotConfigFocusField::MemoryDraft => self.memory_input.as_ref(),
            BotConfigFocusField::None => None,
        }
    }

    fn active_bot_draft_text(&self) -> &str {
        if self.is_add_member_search_active() {
            return &self.add_member_query;
        }
        if let Some(field) = self.openbot_text_focus {
            return match field {
                OpenBotInspectorTextField::BotName => &self.bot_draft_name,
                OpenBotInspectorTextField::BotTitle => &self.bot_draft_title,
                OpenBotInspectorTextField::BotDescription => &self.bot_draft_description,
                OpenBotInspectorTextField::BotInstructions => &self.bot_draft_persona,
                OpenBotInspectorTextField::BotBackupModelDraft => &self.bot_backup_model_draft,
                OpenBotInspectorTextField::BotFolderDraft => &self.bot_folder_draft,
                OpenBotInspectorTextField::ChannelName => &self.channel_draft_name,
                OpenBotInspectorTextField::ChannelTitle => &self.channel_draft_title,
                OpenBotInspectorTextField::ChannelInstructions => &self.channel_draft_instructions,
                OpenBotInspectorTextField::ChannelMemoryDraft => &self.channel_memory_draft,
                OpenBotInspectorTextField::ChannelFolderDraft => &self.channel_folder_draft,
            };
        }
        match self.bot_config_focus {
            BotConfigFocusField::Persona => &self.bot_draft_persona,
            BotConfigFocusField::Model => &self.bot_draft_model,
            BotConfigFocusField::CodingWorkspace => &self.coding_draft_workspace,
            BotConfigFocusField::CodingModel => &self.coding_draft_model_override,
            BotConfigFocusField::MemoryDraft => &self.memory_draft,
            BotConfigFocusField::None => "",
        }
    }

    fn active_bot_draft_mut(&mut self) -> Option<&mut String> {
        if self.is_add_member_search_active() {
            return Some(&mut self.add_member_query);
        }
        if let Some(field) = self.openbot_text_focus {
            return Some(match field {
                OpenBotInspectorTextField::BotName => &mut self.bot_draft_name,
                OpenBotInspectorTextField::BotTitle => &mut self.bot_draft_title,
                OpenBotInspectorTextField::BotDescription => &mut self.bot_draft_description,
                OpenBotInspectorTextField::BotInstructions => &mut self.bot_draft_persona,
                OpenBotInspectorTextField::BotBackupModelDraft => &mut self.bot_backup_model_draft,
                OpenBotInspectorTextField::BotFolderDraft => &mut self.bot_folder_draft,
                OpenBotInspectorTextField::ChannelName => &mut self.channel_draft_name,
                OpenBotInspectorTextField::ChannelTitle => &mut self.channel_draft_title,
                OpenBotInspectorTextField::ChannelInstructions => {
                    &mut self.channel_draft_instructions
                }
                OpenBotInspectorTextField::ChannelMemoryDraft => &mut self.channel_memory_draft,
                OpenBotInspectorTextField::ChannelFolderDraft => &mut self.channel_folder_draft,
            });
        }
        match self.bot_config_focus {
            BotConfigFocusField::Persona => Some(&mut self.bot_draft_persona),
            BotConfigFocusField::Model => Some(&mut self.bot_draft_model),
            BotConfigFocusField::CodingWorkspace => Some(&mut self.coding_draft_workspace),
            BotConfigFocusField::CodingModel => Some(&mut self.coding_draft_model_override),
            BotConfigFocusField::MemoryDraft => Some(&mut self.memory_draft),
            BotConfigFocusField::None => None,
        }
    }

    pub fn active_bot_input_text_and_preedit(&self, cx: &App) -> (String, Option<String>) {
        let committed = self.active_bot_draft_text().to_string();
        if let Some(ctrl) = self.active_bot_controller() {
            ctrl.read(cx).text_and_preedit(committed)
        } else {
            (committed, None)
        }
    }

    fn now_epoch_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn sync_bot_autosave_from_active_field(&mut self) {
        if self.avatar_editor_open {
            // The centered Avatar & Name modal uses an explicit Save button; edits must not
            // mark bot_autosave dirty or flush on cancel/close.
            return;
        }
        let now = Self::now_epoch_ms();
        match self.openbot_text_focus {
            Some(OpenBotInspectorTextField::BotName) => {
                let draft = self.bot_draft_name.clone();
                self.bot_autosave.edit_name(draft, now);
            }
            Some(OpenBotInspectorTextField::BotDescription) => {
                let draft = self.bot_draft_description.clone();
                self.bot_autosave.edit_bio(draft, now);
            }
            _ => {}
        }
    }

    pub fn push_bot_input_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_bot_input_active() {
            return false;
        }
        if let Some(ctrl) = self.active_bot_controller().cloned() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_bot_draft_mut() {
            dst.push_str(text);
            self.sync_bot_autosave_from_active_field();
            cx.notify();
            return true;
        }
        false
    }

    pub fn clear_active_bot_input(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_bot_input_active() {
            return false;
        }
        if let Some(ctrl) = self.active_bot_controller().cloned() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_bot_draft_mut() {
            dst.clear();
            self.sync_bot_autosave_from_active_field();
            cx.notify();
            return true;
        }
        false
    }

    pub fn is_active_bot_input_multiline(&self) -> bool {
        matches!(
            self.openbot_text_focus,
            Some(
                OpenBotInspectorTextField::BotDescription
                    | OpenBotInspectorTextField::BotInstructions
                    | OpenBotInspectorTextField::ChannelInstructions
                    | OpenBotInspectorTextField::ChannelMemoryDraft
            )
        )
    }

    pub fn set_active_bot_input_text(&mut self, next: String, cx: &mut Context<Self>) -> bool {
        if !self.is_bot_input_active() {
            return false;
        }
        if let Some(ctrl) = self.active_bot_controller().cloned() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_bot_draft_mut() {
            *dst = next;
            self.sync_bot_autosave_from_active_field();
            cx.notify();
            return true;
        }
        false
    }

    pub fn handle_bot_non_char_key(
        &mut self,
        key: &str,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_bot_input_active() {
            return false;
        }
        match key {
            "backspace" | "delete" => {
                let changed = if let Some(dst) = self.active_bot_draft_mut() {
                    if is_alt {
                        delete_prev_word(dst)
                    } else {
                        pop_last_char(dst)
                    }
                } else {
                    false
                };
                if changed {
                    self.sync_bot_autosave_from_active_field();
                    cx.notify();
                }
                true
            }
            "tab" => {
                if self.avatar_editor_open {
                    let next = match self.openbot_text_focus {
                        Some(OpenBotInspectorTextField::BotName) => {
                            OpenBotInspectorTextField::BotTitle
                        }
                        Some(OpenBotInspectorTextField::BotTitle) => {
                            OpenBotInspectorTextField::BotDescription
                        }
                        _ => OpenBotInspectorTextField::BotName,
                    };
                    self.focus_openbot_text_field(next, cx);
                    return true;
                }
                self.bot_config_focus = match self.bot_config_focus {
                    BotConfigFocusField::Persona => BotConfigFocusField::Model,
                    BotConfigFocusField::Model => BotConfigFocusField::Persona,
                    BotConfigFocusField::CodingWorkspace => BotConfigFocusField::CodingModel,
                    BotConfigFocusField::CodingModel => BotConfigFocusField::CodingWorkspace,
                    BotConfigFocusField::MemoryDraft => BotConfigFocusField::None,
                    BotConfigFocusField::None => BotConfigFocusField::None,
                };
                cx.notify();
                true
            }
            "enter" => {
                if self.is_add_member_search_active() {
                    if let Some(first) = filter_add_member_candidates(
                        &self.add_member_candidates,
                        &self.add_member_query,
                    )
                    .first()
                    .map(|c| c.user_id)
                    {
                        self.request_add_member_to_active_group(first);
                        cx.notify();
                    }
                    return true;
                }
                if let Some(field) = self.openbot_text_focus {
                    match field {
                        OpenBotInspectorTextField::BotDescription => {
                            self.bot_draft_description.push('\n');
                            self.sync_bot_autosave_from_active_field();
                        }
                        OpenBotInspectorTextField::BotInstructions => {
                            self.bot_draft_persona.push('\n');
                        }
                        OpenBotInspectorTextField::ChannelInstructions => {
                            self.channel_draft_instructions.push('\n');
                        }
                        OpenBotInspectorTextField::BotName
                        | OpenBotInspectorTextField::BotTitle => {
                            if self.commit_bot_identity_draft() && self.avatar_editor_open {
                                self.close_bot_identity_avatar_editor();
                            }
                        }
                        OpenBotInspectorTextField::BotBackupModelDraft => {
                            self.add_bot_backup_model_from_draft();
                        }
                        OpenBotInspectorTextField::BotFolderDraft => {
                            self.add_bot_folder_from_draft();
                        }
                        OpenBotInspectorTextField::ChannelName
                        | OpenBotInspectorTextField::ChannelTitle => {
                            self.commit_channel_identity_draft();
                        }
                        OpenBotInspectorTextField::ChannelMemoryDraft => {
                            self.add_channel_memory_from_draft();
                        }
                        OpenBotInspectorTextField::ChannelFolderDraft => {
                            self.add_channel_folder_from_draft();
                        }
                    }
                    cx.notify();
                    return true;
                }
                if self.bot_config_focus == BotConfigFocusField::MemoryDraft {
                    if !self.submit_memory_draft() {
                        self.bot_config_focus = BotConfigFocusField::None;
                    }
                    cx.notify();
                    return true;
                }
                if self.bot_config_focus == BotConfigFocusField::Persona {
                    self.bot_draft_persona.push('\n');
                    cx.notify();
                } else {
                    self.bot_config_focus = BotConfigFocusField::None;
                    cx.notify();
                }
                true
            }
            "escape" if self.openbot_text_focus.is_some() => {
                self.openbot_text_focus = None;
                cx.notify();
                true
            }
            "escape" if self.bot_config_focus == BotConfigFocusField::MemoryDraft => {
                self.bot_config_focus = BotConfigFocusField::None;
                cx.notify();
                true
            }
            "escape" if self.is_add_member_search_active() => {
                if !self.add_member_query.is_empty() {
                    self.add_member_query.clear();
                } else {
                    self.close_add_member_picker();
                }
                cx.notify();
                true
            }
            _ => false,
        }
    }

    pub fn replace_and_mark_bot_input(
        &mut self,
        new_text: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.ensure_bot_inputs(cx);
        let commit = self
            .active_bot_controller()
            .cloned()
            .and_then(|c| c.update(cx, |ctrl, _| ctrl.handle_replace_and_mark(new_text)));
        if let Some(txt) = commit.as_ref() {
            if let Some(dst) = self.active_bot_draft_mut() {
                dst.push_str(txt);
            }
            self.sync_bot_autosave_from_active_field();
        }
        cx.notify();
        commit
    }

    pub fn set_bot_ime_preedit(&mut self, preedit: Option<&str>, cx: &mut Context<Self>) {
        self.ensure_bot_inputs(cx);
        if let Some(ctrl) = self.active_bot_controller().cloned() {
            ctrl.update(cx, |c, _| {
                c.ime_preedit = preedit.filter(|s| !s.is_empty()).map(str::to_string);
            });
            cx.notify();
        }
    }

    pub fn clear_all_bot_preedits(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        let controllers = [
            self.add_member_search_input.clone(),
            self.persona_input.clone(),
            self.model_input.clone(),
            self.coding_workspace_input.clone(),
            self.coding_model_input.clone(),
            self.memory_input.clone(),
            self.openbot_text_input.clone(),
        ];
        for ctrl in controllers.into_iter().flatten() {
            if ctrl.read(cx).ime_preedit.is_some() {
                ctrl.update(cx, |c, _| {
                    c.ime_preedit = None;
                });
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    pub fn blur_bot_input(&mut self) {
        self.bot_config_focus = BotConfigFocusField::None;
        self.openbot_text_focus = None;
        self.add_member_search_focused = false;
    }
}

pub const BOT_IDENTITY_AUTOSAVE_DEBOUNCE_MS: u64 = 400;
pub const AGENT_SETTINGS_AUTOSAVE_DEBOUNCE_MS: u64 = BOT_IDENTITY_AUTOSAVE_DEBOUNCE_MS;
pub const BOT_PROFILE_NAME_MAX_CHARS: usize = 80;

/// Validates an OpenBot Agent/Bot profile display name (`1..=80` non-whitespace chars, `UI-F16`).
pub fn validate_bot_profile_name(name: &str) -> Result<(), &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Agent name cannot be empty");
    }
    if trimmed.chars().count() > BOT_PROFILE_NAME_MAX_CHARS {
        return Err("Agent name exceeds 80 character limit");
    }
    Ok(())
}

/// Outcome returned by [`ContextInspector::try_start_new_chat_from_settings`] (`UI-F16-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewChatFromSettingsOutcome {
    pub new_chat_busy_toast: bool,
    pub chat_reset: bool,
    pub toast_message: Option<&'static str>,
}

/// Single-source-of-truth `400ms` debounced autosave state for Bot Settings Name/Title/Description (`UI-F16`),
/// supporting dirty-flush to the previous agent before switching and optimistic rollback on save error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotIdentityAutosaveState {
    pub active_agent_id: String,
    pub dirty: bool,
    pub last_edit_ms: u64,
    pub debounce_ms: u64,
    pub committed_name: String,
    pub committed_bio: String,
    pub draft_name: String,
    pub draft_bio: String,
    pub save_error: Option<String>,
    pub last_flushed_ms: Option<u64>,
    pub last_flushed_agent_id: Option<String>,
    pub last_flushed_name: Option<String>,
    pub last_flushed_bio: Option<String>,
    pub flush_count: usize,
}

impl Default for BotIdentityAutosaveState {
    fn default() -> Self {
        Self::new("", "", "")
    }
}

impl BotIdentityAutosaveState {
    pub fn new(
        agent_id: impl Into<String>,
        name: impl Into<String>,
        bio: impl Into<String>,
    ) -> Self {
        let name_s = name.into();
        let bio_s = bio.into();
        Self {
            active_agent_id: agent_id.into(),
            dirty: false,
            last_edit_ms: 0,
            debounce_ms: BOT_IDENTITY_AUTOSAVE_DEBOUNCE_MS,
            committed_name: name_s.clone(),
            committed_bio: bio_s.clone(),
            draft_name: name_s,
            draft_bio: bio_s,
            save_error: None,
            last_flushed_ms: None,
            last_flushed_agent_id: None,
            last_flushed_name: None,
            last_flushed_bio: None,
            flush_count: 0,
        }
    }

    pub fn edit_name(&mut self, name: impl Into<String>, now_ms: u64) {
        self.draft_name = name.into();
        self.save_error = validate_bot_profile_name(&self.draft_name)
            .err()
            .map(str::to_string);
        self.record_edit(now_ms);
    }

    pub fn edit_bio(&mut self, bio: impl Into<String>, now_ms: u64) {
        self.draft_bio = bio.into();
        self.save_error = None;
        self.record_edit(now_ms);
    }

    pub fn record_edit(&mut self, now_ms: u64) {
        self.dirty = true;
        self.last_edit_ms = now_ms;
    }

    pub fn should_flush(&self, now_ms: u64) -> bool {
        self.dirty && now_ms.saturating_sub(self.last_edit_ms) >= self.debounce_ms
    }

    pub fn flush_now(&mut self) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        if let Err(err) = validate_bot_profile_name(&self.draft_name) {
            let err_s = err.to_string();
            self.on_save_failed(err_s.clone());
            return Err(err_s);
        }
        self.committed_name = self.draft_name.clone();
        self.committed_bio = self.draft_bio.clone();
        self.dirty = false;
        self.save_error = None;
        self.last_flushed_agent_id = Some(self.active_agent_id.clone());
        self.last_flushed_name = Some(self.committed_name.clone());
        self.last_flushed_bio = Some(self.committed_bio.clone());
        self.flush_count = self.flush_count.saturating_add(1);
        Ok(())
    }

    pub fn flush_if_due(&mut self, now_ms: u64) -> bool {
        if self.should_flush(now_ms) && self.flush_now().is_ok() {
            self.last_flushed_ms = Some(now_ms);
            true
        } else {
            false
        }
    }

    /// Strictly flushes any pending edits to the PREVIOUS `active_agent_id` BEFORE replacing
    /// the active agent state with `(next_id, next_name, next_bio)` (`T2-F16-01`).
    pub fn flush_before_agent_switch(
        &mut self,
        next_id: impl Into<String>,
        next_name: impl Into<String>,
        next_bio: impl Into<String>,
    ) -> bool {
        let next_id_s = next_id.into();
        let next_name_s = next_name.into();
        let next_bio_s = next_bio.into();
        if self.active_agent_id == next_id_s && !next_id_s.is_empty() {
            if !self.dirty {
                self.committed_name = next_name_s.clone();
                self.committed_bio = next_bio_s.clone();
                self.draft_name = next_name_s;
                self.draft_bio = next_bio_s;
            }
            return false;
        }
        let flushed_prev = if self.dirty && !self.active_agent_id.is_empty() {
            self.flush_now().is_ok()
        } else {
            false
        };
        self.active_agent_id = next_id_s;
        self.committed_name = next_name_s.clone();
        self.committed_bio = next_bio_s.clone();
        self.draft_name = next_name_s;
        self.draft_bio = next_bio_s;
        self.dirty = false;
        self.save_error = None;
        flushed_prev
    }

    /// Rolls draft fields back to the last committed values and records `save_error` (`T2-F16-04`).
    pub fn on_save_failed(&mut self, err: impl Into<String>) {
        self.draft_name = self.committed_name.clone();
        self.draft_bio = self.committed_bio.clone();
        self.dirty = false;
        self.save_error = Some(err.into());
    }
}

/// Pure render route resolved by `ContextInspector::render` when hosted inside the unified `SidePanel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextInspectorRenderRoute {
    Closed,
    ClassicDrawer,
    OpenBotBotSettingsRoot,
    OpenBotBotSubpage(OpenBotSettingsSubpage),
    OpenBotChannelSettingsRoot,
    OpenBotChannelSubpage(OpenBotSettingsSubpage),
    OpenBotContactProfileRoot,
    OpenBotSharedMediaSubpage,
}

impl ContextInspector {
    /// Syncs `ContextInspector` open/embedded state for the unified OpenBot Right `SidePanel` (`UI-F15-01`).
    pub fn sync_inspector_for_unified_side_panel(&mut self, settings_visible: bool) {
        self.embedded_in_side_panel = true;
        if settings_visible {
            self.open();
        } else {
            self.close();
        }
    }

    /// Resolves the live OpenBot settings/profile view route (consumed directly by `ContextInspector::render`).
    pub fn resolve_context_inspector_render_route(&self) -> ContextInspectorRenderRoute {
        if !self.is_open {
            return ContextInspectorRenderRoute::Closed;
        }
        if !self.embedded_in_side_panel && !self.floating_card_mode {
            return ContextInspectorRenderRoute::ClassicDrawer;
        }
        if let Some(ob_s) = self.openbot_subpage {
            if ob_s == OpenBotSettingsSubpage::SharedMedia {
                return ContextInspectorRenderRoute::OpenBotSharedMediaSubpage;
            }
            if self.profile.is_bot {
                return ContextInspectorRenderRoute::OpenBotBotSubpage(ob_s);
            }
            if self.members.is_group_or_channel {
                return ContextInspectorRenderRoute::OpenBotChannelSubpage(ob_s);
            }
            return ContextInspectorRenderRoute::OpenBotSharedMediaSubpage;
        }
        if self.profile.is_bot {
            ContextInspectorRenderRoute::OpenBotBotSettingsRoot
        } else if self.members.is_group_or_channel {
            ContextInspectorRenderRoute::OpenBotChannelSettingsRoot
        } else {
            ContextInspectorRenderRoute::OpenBotContactProfileRoot
        }
    }

    /// Triggers one-click `@handle` copy feedback toast & clipboard action (`UI-F16-02`).
    pub fn trigger_copy_bot_handle(&mut self) -> Option<String> {
        let handle = self.profile.username.trim().trim_start_matches('@');
        if handle.is_empty() {
            return None;
        }
        let full_handle = format!("@{handle}");
        let msg = format!(
            "{}: {full_handle}",
            tr_str(&self.language_id, "已复制", "Copied")
        );
        self.copied_feedback = Some(msg.clone());
        self.pending_action = Some(InspectorAction::CopyText(full_handle));
        Some(msg)
    }

    /// Navigates into a bot settings drill-down subpage and returns the updated breadcrumb label (`UI-F16-04`).
    pub fn open_bot_subpage(&mut self, subpage: OpenBotSettingsSubpage) -> &'static str {
        self.openbot_subpage = Some(subpage);
        subpage.title(&self.language_id)
    }

    /// Drills into the chronological flow timeline for a specific summarized activity topic.
    pub fn open_activity_topic_detail(&mut self, topic_id: String) {
        self.selected_activity_topic_id = Some(topic_id);
        self.activity_detail_menu_open = false;
        self.activity_filter_menu_open = false;
        self.openbot_subpage = Some(OpenBotSettingsSubpage::ActivityDetail);
    }
}

impl Default for ContextInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for ContextInspector {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            if self.copied_feedback.is_some() {
                self.clear_copied_feedback();
            }
            return div()
                .w(px(0.0))
                .h_full()
                .overflow_hidden()
                .into_any_element();
        }
        let pal = self.palette;
        if !self.profile.is_bot
            && !self.members.is_group_or_channel
            && self.active_tab == InspectorTab::Members
        {
            self.active_tab = InspectorTab::Profile;
        }
        let active_tab = self.active_tab;
        let allow_owner_subpages =
            self.profile.is_viewer_owner && self.active_fabushi_bot.is_some();
        let subpage = if self.profile.is_bot
            && allow_owner_subpages
            && matches!(active_tab, InspectorTab::Profile | InspectorTab::Members)
        {
            self.subpage
        } else {
            InspectorSubpage::Main
        };
        if self.embedded_in_side_panel || self.floating_card_mode {
            self.ensure_bot_inputs(cx);
            let lang = self.language_id.as_str();
            let ob = pal.openbot_palette();
            let is_floating = self.floating_card_mode;
            let subpage = if self.profile.is_bot && allow_owner_subpages {
                self.subpage
            } else {
                InspectorSubpage::Main
            };
            let ob_sub = self.openbot_subpage;
            let in_subpage = subpage != InspectorSubpage::Main || ob_sub.is_some();

            let subpage_title: Option<&str> = if let Some(s) = ob_sub {
                Some(s.title(lang))
            } else {
                match subpage {
                    InspectorSubpage::ComputersList => Some(tr_str(lang, "远程电脑", "Computers")),
                    InspectorSubpage::BotConfigEditor => {
                        Some(tr_str(lang, "模型与配置", "Model & Config"))
                    }
                    InspectorSubpage::Main => None,
                }
            };

            let route = self.resolve_context_inspector_render_route();
            let body: AnyElement = match route {
                ContextInspectorRenderRoute::OpenBotSharedMediaSubpage => {
                    render_shared_media_panel(&self.shared_media, pal, lang, cx)
                }
                ContextInspectorRenderRoute::OpenBotBotSubpage(ob_s) => {
                    render_openbot_bot_subpage(self, ob_s, pal, lang, cx)
                }
                ContextInspectorRenderRoute::OpenBotChannelSubpage(ob_s) => {
                    render_openbot_channel_subpage(self, ob_s, pal, lang, cx)
                }
                ContextInspectorRenderRoute::OpenBotBotSettingsRoot => match subpage {
                    InspectorSubpage::Main => render_openbot_bot_settings_root(self, pal, lang, cx),
                    InspectorSubpage::ComputersList => {
                        render_bot_computers_subpage(self, pal, lang, cx)
                    }
                    InspectorSubpage::BotConfigEditor => {
                        render_bot_config_editor(self, pal, lang, cx)
                    }
                },
                ContextInspectorRenderRoute::OpenBotChannelSettingsRoot => {
                    render_openbot_channel_settings_root(self, pal, lang, cx)
                }
                ContextInspectorRenderRoute::OpenBotContactProfileRoot
                | ContextInspectorRenderRoute::Closed
                | ContextInspectorRenderRoute::ClassicDrawer => {
                    render_openbot_contact_profile_root(self, pal, lang, cx)
                }
            };

            let is_dark = pal.mode.is_dark();
            let floating_bg = if is_dark {
                rgb(0x1C1C1E).into()
            } else {
                rgb(0xFFFFFF).into()
            };
            let close_hover_bg = if is_dark {
                Rgba {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.09,
                }
            } else {
                Rgba {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.06,
                }
            };
            let is_activity_detail = ob_sub == Some(OpenBotSettingsSubpage::ActivityDetail);
            return div()
                .id("openbot-embedded-settings-root")
                .relative()
                .w_full()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .h_full()
                .bg(if is_floating { floating_bg } else { ob.bg_canvas() })
                .flex()
                .flex_col()
                .when(in_subpage && is_activity_detail, |col| {
                    col.child(
                        crate::views::drawer::bot_activity_view::render_bot_activity_detail_header(
                            self, pal, lang, cx,
                        ),
                    )
                })
                .when(in_subpage && !is_activity_detail, |col| {
                    let title = subpage_title.unwrap_or("").to_string();
                    col.child(
                        div()
                            .id("openbot-settings-subpage-header")
                            .h(px(44.0))
                            .flex_shrink_0()
                            .px(px(12.0))
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("inspector-breadcrumb-root")
                                    .cursor_pointer()
                                    .h(px(28.0))
                                    .px(px(7.0))
                                    .rounded(px(8.0))
                                    .hover(move |s| s.bg(close_hover_bg))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(13.0))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.navigate_back_subpage();
                                            cx.notify();
                                        }),
                                    )
                                    .child(crate::theme::tg_icon_rgba(
                                        IconName::BackArrow,
                                        14.0,
                                        ob.text_muted(),
                                    ))
                                    .child(tr_str(lang, "返回", "Back")),
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .truncate()
                                    .child(title),
                            )
                            .child(if is_floating {
                                div()
                                    .id("floating-profile-subpage-close-btn")
                                    .cursor_pointer()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .hover(move |s| s.bg(close_hover_bg))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.pending_openbot_action = Some(
                                                OpenBotInspectorAction::CloseFloatingProfileCard,
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(crate::views::stage::openbot_stage_chrome::openbot_stage_icon(
                                        crate::views::stage::openbot_stage_chrome::OpenBotStageIcon::Close,
                                        14.0,
                                        ob.text_muted(),
                                    ))
                                    .into_any_element()
                            } else {
                                div().w(px(48.0)).into_any_element()
                            }),
                    )
                })
                .child(
                    if route == ContextInspectorRenderRoute::OpenBotBotSettingsRoot
                        && subpage == InspectorSubpage::Main
                    {
                        div()
                            .id("inspector-bot-profile-host")
                            .flex_1()
                            .w_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .h_full()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(body)
                            .into_any_element()
                    } else {
                        div()
                            .id("inspector-tab-scroll")
                            .flex_1()
                            .w_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .px(px(if is_floating { 14.0 } else { 15.0 }))
                            .pt(px(if is_floating && !in_subpage {
                                20.0
                            } else if is_floating {
                                12.0
                            } else {
                                16.0
                            }))
                            .pb(px(if is_floating { 18.0 } else { 28.0 }))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .flex()
                            .flex_col()
                            .child(body)
                            .into_any_element()
                    },
                )
                .when(is_floating && !in_subpage, |el| {
                    let close_top = if self.floating_card_compact { 10.0 } else { 12.0 };
                    el.child(
                        div()
                            .id("floating-profile-close-btn")
                            .cursor_pointer()
                            .absolute()
                            .top(px(close_top))
                            .right(px(12.0))
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded_full()
                            .hover(move |s| s.bg(close_hover_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.pending_openbot_action =
                                        Some(OpenBotInspectorAction::CloseFloatingProfileCard);
                                    cx.notify();
                                }),
                            )
                            .child(crate::views::stage::openbot_stage_chrome::openbot_stage_icon(
                                crate::views::stage::openbot_stage_chrome::OpenBotStageIcon::Close,
                                15.0,
                                ob.text_muted(),
                            )),
                    )
                })
                .into_any_element();
        }

        if (self.profile.is_bot
            && (subpage == InspectorSubpage::BotConfigEditor
                || (subpage == InspectorSubpage::Main
                    && active_tab == InspectorTab::Members
                    && self
                        .active_fabushi_bot
                        .as_ref()
                        .and_then(|b| b.coding_agent.as_ref())
                        .is_some())))
            || (!self.profile.is_bot
                && active_tab == InspectorTab::Members
                && self.add_member_picker_open)
        {
            self.ensure_bot_inputs(cx);
        }
        let lang = self.language_id.as_str();

        let body = match active_tab {
            InspectorTab::Profile => {
                if self.profile.is_bot {
                    match subpage {
                        InspectorSubpage::Main => render_bot_profile_main(self, pal, lang, cx),
                        InspectorSubpage::ComputersList => {
                            render_bot_computers_subpage(self, pal, lang, cx)
                        }
                        InspectorSubpage::BotConfigEditor => {
                            render_bot_config_editor(self, pal, lang, cx)
                        }
                    }
                } else {
                    render_contact_profile_panel_with_secret_chat(
                        &self.profile,
                        &self.members,
                        &self.shared_media,
                        &self.collapsed_sections,
                        self.is_secret_chat_active,
                        self.secret_chat.as_ref(),
                        self.is_encrypted_group_active,
                        self.is_contact_blocked,
                        self.copied_feedback.as_ref(),
                        pal,
                        lang,
                        cx,
                    )
                }
            }
            InspectorTab::Members => {
                if self.profile.is_bot {
                    match subpage {
                        InspectorSubpage::Main => {
                            render_bot_agent_and_computer_tab(self, pal, lang, cx)
                        }
                        InspectorSubpage::ComputersList => {
                            render_bot_computers_subpage(self, pal, lang, cx)
                        }
                        InspectorSubpage::BotConfigEditor => {
                            render_bot_config_editor(self, pal, lang, cx)
                        }
                    }
                } else {
                    render_members_panel_with_picker(self, pal, lang, cx)
                }
            }
            InspectorTab::SharedMedia => {
                render_shared_media_panel(&self.shared_media, pal, lang, cx)
            }
            InspectorTab::Settings => {
                if self.profile.is_bot {
                    render_bot_settings_tab(self, pal, lang, cx)
                } else {
                    render_settings_and_stats_panel_with_admin(self, pal, lang, cx)
                }
            }
        };

        let is_dark = pal.mode.is_dark();
        let header_height = if subpage == InspectorSubpage::Main {
            44.0
        } else {
            48.0
        };
        let drawer_bg = if pal.is_apple_style() {
            pal.stage_bg
        } else {
            pal.dialogs_bg
        };

        let header = if subpage != InspectorSubpage::Main {
            let sub_label = match subpage {
                InspectorSubpage::ComputersList => tr_str(lang, "电脑", "Computers"),
                InspectorSubpage::BotConfigEditor => tr_str(lang, "AI Bot 配置", "Bot Config"),
                InspectorSubpage::Main => "",
            };
            div()
                .h(px(header_height))
                .flex_shrink_0()
                .px(px(14.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("inspector-breadcrumb-root")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded_full()
                        .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text_secondary))
                        .hover(|s| s.text_color(rgb(pal.text_primary)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.subpage = InspectorSubpage::Main;
                                this.bot_config_focus = BotConfigFocusField::None;
                                this.pending_action =
                                    Some(InspectorAction::CloseBotComputersSubpage);
                                cx.notify();
                            }),
                        )
                        .child(tg_icon(IconName::BackArrow, 13.0, pal.text_secondary))
                        .child(tr_str(lang, "返回", "Back")),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(sub_label.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .window_control_area(WindowControlArea::Drag),
                )
                .child(Self::close_icon_btn(pal, cx))
        } else {
            div()
                .h(px(header_height))
                .flex_shrink_0()
                .px(px(14.0))
                .flex()
                .items_center()
                .justify_end()
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .window_control_area(WindowControlArea::Drag),
                )
                .child(Self::close_icon_btn(pal, cx))
        };

        let mut root = div()
            .w(px(DRAWER_WIDTH))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(drawer_bg))
            .border_l_1()
            .border_color(pal.separator_rgba())
            .flex()
            .flex_col()
            .child(header);

        if subpage == InspectorSubpage::Main {
            let model = &self.profile;
            let is_owner_fabushi = model.is_viewer_owner && self.active_fabushi_bot.is_some();
            let can_edit_hero = is_owner_fabushi || !model.is_bot;
            let is_verified = model.is_verified
                || model
                    .username
                    .trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case("BotFather");
            let avatar_px = 84.0;
            let avatar_color = if model.avatar_color != 0 {
                model.avatar_color
            } else {
                pal.accent
            };
            let fallback_initials = {
                let trimmed = model.avatar_initials.trim();
                if !trimmed.is_empty() && trimmed != "?" {
                    trimmed.to_string()
                } else {
                    let derived =
                        crate::views::app_shell::shell_truth::derive_initials(&model.name);
                    if derived.is_empty() {
                        if model.is_bot {
                            "BOT".to_string()
                        } else {
                            "?".to_string()
                        }
                    } else {
                        derived
                    }
                }
            };
            let avatar_shadow = vec![BoxShadow {
                color: hsla(0.0, 0.0, 0.0, if is_dark { 0.34 } else { 0.12 }),
                offset: point(px(0.0), px(4.0)),
                blur_radius: px(14.0),
                spread_radius: px(0.0),
            }];
            let core_avatar = if let Some(ref path) = model.avatar_path {
                div()
                    .w(px(avatar_px))
                    .h(px(avatar_px))
                    .rounded_full()
                    .overflow_hidden()
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .shadow(avatar_shadow)
                    .child(
                        img(path.clone())
                            .w(px(avatar_px))
                            .h(px(avatar_px))
                            .object_fit(ObjectFit::Cover),
                    )
                    .into_any_element()
            } else if is_owner_fabushi {
                if let Some(ref fab) = self.active_fabushi_bot {
                    let spin_id = fab.agent_id.clone();
                    let state = GrokPersonaState::from_activity_str(&fab.execution_state, false);
                    let avatar_el = if fab
                        .avatar_shape
                        .eq_ignore_ascii_case(CLASSIC_INITIALS_AVATAR_SHAPE)
                    {
                        render_grok_persona_avatar(
                            &fab.agent_id,
                            &fab.avatar_shape,
                            &fab.avatar_color,
                            &fallback_initials,
                            avatar_px,
                            state,
                            drawer_bg,
                            false,
                        )
                    } else {
                        render_grok_bot_avatar(
                            GrokBotAvatarProps::new(
                                &fab.agent_id,
                                &fab.avatar_shape,
                                &fab.avatar_color,
                                avatar_px,
                            )
                            .with_state(state)
                            .with_follow_pointer(true)
                            .with_surface_bg(drawer_bg),
                        )
                    };
                    div()
                        .id("bot-inspector-grok-avatar")
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_this, _, _, cx| {
                                trigger_grok_avatar_spin(&spin_id);
                                cx.notify();
                            }),
                        )
                        .child(avatar_el)
                        .into_any_element()
                } else {
                    div().into_any_element()
                }
            } else {
                div()
                    .w(px(avatar_px))
                    .h(px(avatar_px))
                    .rounded_full()
                    .bg(rgb(avatar_color))
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .shadow(avatar_shadow)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(26.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(fallback_initials)
                    .into_any_element()
            };

            let status_trimmed = model.status.trim();
            let clean_handle = model.username.trim();
            let (show_green_dot, status_label) = if model.is_bot {
                (true, tr_str(lang, "已连接", "Connected").to_string())
            } else if status_trimmed.eq_ignore_ascii_case("online") || status_trimmed == "在线" {
                (true, tr_str(lang, "在线", "Online").to_string())
            } else if !status_trimmed.is_empty() {
                (false, status_trimmed.to_string())
            } else {
                (false, clean_handle.to_string())
            };

            let edit_badge = can_edit_hero.then(|| {
                div()
                    .id("inspector-hero-edit-btn")
                    .cursor_pointer()
                    .absolute()
                    .bottom(px(0.0))
                    .right(px(0.0))
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded_full()
                    .bg(rgb(pal.modal_bg))
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .shadow(segmented_pill_shadow(pal))
                    .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if is_owner_fabushi {
                                if this.avatar_editor_open {
                                    this.close_bot_identity_avatar_editor();
                                } else {
                                    this.open_bot_identity_avatar_editor(cx);
                                }
                            } else {
                                this.pending_action = Some(InspectorAction::OpenEditPeer);
                            }
                            cx.notify();
                        }),
                    )
                    .child(tg_icon(
                        IconName::Edit,
                        12.0,
                        if self.avatar_editor_open {
                            pal.accent
                        } else {
                            pal.icon_fg
                        },
                    ))
            });

            let hero = div()
                .flex_shrink_0()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .pb(px(6.0))
                .child(
                    div()
                        .relative()
                        .w(px(avatar_px))
                        .h(px(avatar_px))
                        .child(core_avatar)
                        .when_some(edit_badge, |wrap, badge| wrap.child(badge)),
                )
                .child(
                    div()
                        .pt(px(10.0))
                        .px(px(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .text_center()
                                .child(if model.name.is_empty() {
                                    tr_str(lang, "未选择对话", "No chat selected").to_string()
                                } else {
                                    model.name.clone()
                                }),
                        )
                        .when(is_verified, |row| {
                            row.child(tg_icon(IconName::Verified, 15.0, pal.accent))
                        }),
                )
                .when(!status_label.is_empty(), |col| {
                    col.child(
                        div()
                            .pt(px(2.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .when(show_green_dot, |row| {
                                row.child(
                                    div()
                                        .w(px(8.0))
                                        .h(px(8.0))
                                        .rounded_full()
                                        .bg(rgb(pal.online_dot_fg)),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(status_label),
                            ),
                    )
                })
                .when(self.avatar_editor_open && is_owner_fabushi, |col| {
                    col.child(render_bot_avatar_editor_popover(self, pal, lang, cx))
                });

            let track_bg = TdesktopThemePalette::rgba_with_alpha(
                if is_dark { 0xFFFFFF } else { 0x000000 },
                if is_dark { 0.06 } else { 0.045 },
            );
            let mut seg_track = div()
                .w_full()
                .h(px(34.0))
                .p(px(3.0))
                .rounded_full()
                .bg(track_bg)
                .flex()
                .items_center()
                .gap(px(2.0));

            if self.profile.is_bot {
                seg_track = seg_track
                    .child(Self::icon_tab_btn(
                        "inspector-tab-profile",
                        IconName::FolderAll,
                        InspectorTab::Profile,
                        active_tab,
                        pal,
                        cx,
                    ))
                    .child(Self::icon_tab_btn(
                        "inspector-tab-agent",
                        IconName::BotRobot,
                        InspectorTab::Members,
                        active_tab,
                        pal,
                        cx,
                    ))
                    .child(Self::icon_tab_btn(
                        "inspector-tab-media",
                        IconName::Camera,
                        InspectorTab::SharedMedia,
                        active_tab,
                        pal,
                        cx,
                    ))
                    .child(Self::icon_tab_btn(
                        "inspector-tab-settings",
                        IconName::SettingsGear,
                        InspectorTab::Settings,
                        active_tab,
                        pal,
                        cx,
                    ));
            } else {
                seg_track = seg_track.child(Self::icon_tab_btn(
                    "inspector-tab-profile",
                    IconName::ContactsUsers,
                    InspectorTab::Profile,
                    active_tab,
                    pal,
                    cx,
                ));
                if self.members.is_group_or_channel {
                    seg_track = seg_track.child(Self::icon_tab_btn(
                        "inspector-tab-members",
                        IconName::GroupUsers,
                        InspectorTab::Members,
                        active_tab,
                        pal,
                        cx,
                    ));
                }
                seg_track = seg_track
                    .child(Self::icon_tab_btn(
                        "inspector-tab-media",
                        IconName::Camera,
                        InspectorTab::SharedMedia,
                        active_tab,
                        pal,
                        cx,
                    ))
                    .child(Self::icon_tab_btn(
                        "inspector-tab-settings",
                        IconName::SettingsGear,
                        InspectorTab::Settings,
                        active_tab,
                        pal,
                        cx,
                    ));
            }

            root = root.child(hero).child(
                div()
                    .flex_shrink_0()
                    .px(px(14.0))
                    .pt(px(8.0))
                    .pb(px(10.0))
                    .child(seg_track),
            );
        }

        let fapp_apps_el = if active_tab == InspectorTab::Profile
            && !self.fapp_inspector_sections.is_empty()
        {
            Some(
                crate::components::bots::fapp_host_ui::render_context_inspector_fapp_sections(
                    &self.fapp_inspector_sections,
                    pal,
                    lang,
                    |this, app_id, cx| {
                        this.pending_fapp_open_app_id = Some(app_id);
                        cx.notify();
                    },
                    |this, app_id, action_id, cx| {
                        this.pending_fapp_widget_action = Some((app_id, action_id));
                        cx.notify();
                    },
                    cx,
                ),
            )
        } else {
            None
        };

        root.child(
            div()
                .id("inspector-tab-scroll")
                .flex_1()
                .min_h(px(0.0))
                .px(px(12.0))
                .pb(px(18.0))
                .pt(px(4.0))
                .overflow_y_scroll()
                .child(body)
                .when_some(fapp_apps_el, |scroll, el| scroll.child(el)),
        )
        .into_any_element()
    }
}

impl ContextInspector {
    fn close_icon_btn(pal: TdesktopThemePalette, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("inspector-header-close")
            .occlude()
            .cursor_pointer()
            .w(px(28.0))
            .h(px(28.0))
            .rounded_full()
            .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _e, _w, cx| {
                    cx.stop_propagation();
                    this.bot_config_focus = BotConfigFocusField::None;
                    this.avatar_editor_open = false;
                    this.close_add_member_picker();
                    this.close();
                    cx.notify();
                }),
            )
            .child(tg_icon(IconName::Close, 14.0, pal.icon_fg))
    }

    fn icon_tab_btn(
        id: &'static str,
        icon: IconName,
        tab: InspectorTab,
        active: InspectorTab,
        pal: TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sel = tab == active;
        div()
            .id(id)
            .cursor_pointer()
            .flex_1()
            .h_full()
            .rounded_full()
            .when(sel, |el| {
                el.bg(segmented_active_bg(pal))
                    .shadow(segmented_pill_shadow(pal))
            })
            .when(!sel, |el| {
                el.hover(move |s| {
                    s.bg(TdesktopThemePalette::rgba_with_alpha(
                        if pal.mode.is_dark() {
                            0xFFFFFF
                        } else {
                            0x000000
                        },
                        0.04,
                    ))
                })
            })
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _e, _w, cx| {
                    this.set_tab(tab);
                    cx.notify();
                }),
            )
            .child(tg_icon(
                icon,
                15.0,
                if sel {
                    pal.text_primary
                } else {
                    pal.text_secondary
                },
            ))
    }
}
