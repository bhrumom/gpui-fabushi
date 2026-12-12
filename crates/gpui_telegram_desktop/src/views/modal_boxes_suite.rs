use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::boxes::edit_privacy_box::PrivacyRuleOption;
use crate::views::boxes::modal_render::render_dialog_overlay;
pub use crate::views::boxes::modal_types::{
    ActiveTextField, CallLogEntry, ContactModalRecord, ModalActionOutcome, ModalDialogKind,
    StorySlideEntry,
};
use zeroize::Zeroize;
use crate::views::boxes::report_messages_box::ReportReason;
use gpui::*;
use gpui_telegram_client::ProxyEndpointRecord;

pub struct ActiveModalDialog {
    pub kind: Option<ModalDialogKind>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub active_field: ActiveTextField,
    pub primary_input: String,
    pub secondary_input: String,
    pub tertiary_input: String,
    pub validation_error: Option<String>,
    pub poll_options: Vec<String>,
    pub poll_anonymous: bool,
    pub poll_multiple: bool,
    pub poll_quiz_mode: bool,
    pub poll_correct_idx: usize,
    pub flag_a: bool,
    pub flag_b: bool,
    pub selected_members: Vec<String>,
    pub contacts_list: Vec<(String, String, String, u32, bool)>,
    pub call_logs: Vec<CallLogEntry>,
    pub calls_missed_only: bool,
    pub proxies: Vec<ProxyEndpointRecord>,
    pub new_proxy_kind: String,
    pub target_lang: String,
    pub translated_text: Option<String>,
    pub crop_aspect: String,
    pub rotation_deg: u32,
    pub brush_color: u32,
    pub media_spoiler: bool,
    pub send_uncompressed: bool,
    pub media_editor_confirm_discard: bool,
    pub selected_report_reason: Option<ReportReason>,
    pub selected_privacy_rule: PrivacyRuleOption,
    pub selected_wallpaper_id: String,
    pub iv_zoom_pct: u32,
    pub iv_serif: bool,
    pub iv_sepia: bool,
    pub stories: Vec<StorySlideEntry>,
    pub story_slide_idx: usize,
    pub story_media_path: Option<String>,
    pub story_media_type: String,
    pub story_privacy_mode: String,
    pub story_ttl_hours: u32,
    pub story_allow_user_ids: Vec<u64>,
    pub privacy_allow_user_ids: Vec<u64>,
    pub privacy_deny_user_ids: Vec<u64>,
    pub export_status_path: Option<String>,
    pub forward_targets: Vec<(u64, String, String, u32)>,
    pub pending_outcome: Option<ModalActionOutcome>,
    // M4 extended modal state
    pub poll_hide_results_until_close: bool,
    pub poll_revoting_disabled: bool,
    pub poll_shuffle_options: bool,
    pub poll_close_period_secs: Option<u32>,
    pub forward_silent: bool,
    pub schedule_when_online: bool,
    pub schedule_preset_mins: i64,
    pub schedule_repeat_secs: Option<u32>,
    pub location_mode: u8, // 0 = Static Pin, 1 = Live Location, 2 = Venue
    pub location_live_period_secs: u32,
    pub selected_tag_emoji: String,
    // M4 Part 2: Translation, Contacts CRUD, Peer Avatar & Group/Channel Admin modal state
    pub translate_loading: bool,
    pub translate_error: Option<String>,
    pub translate_provider: Option<String>,
    pub translate_message_ctx: Option<(i64, i64)>,
    pub contacts_meta: Vec<ContactModalRecord>,
    pub pending_peer_avatar_path: Option<String>,
    pub admin_member_tab: u8,
    pub admin_rights_mask: u32,
    pub admin_banned_mask: u32,
    pub admin_restrict_duration_secs: Option<i64>,
    pub admin_slowmode_seconds: u32,
    pub admin_no_forwards: bool,
    pub admin_is_forum: bool,
    pub invite_usage_limit: Option<u32>,
    pub invite_expire_secs: Option<i64>,
    pub invite_request_needed: bool,
    pub selected_transfer_user_id: Option<u64>,
    pub topic_icon_color: i32,
    pub topic_is_pinned: bool,
    pub topic_is_closed: bool,
    // M5 Part 2: BotDeveloperConsole state
    pub bot_dev_tab: u8,
    pub bot_dev_can_read_all_group_messages: bool,
    pub bot_dev_rotated_token: Option<String>,
    pub bot_dev_confirm_rotate: bool,
    pub bot_dev_lang_code: String,
    pub bot_dev_localized_entries: Vec<gpui_telegram_client::net::m2_dtos::BotLocalizedInfoDto>,
    pub bot_dev_media_previews: Vec<gpui_telegram_client::net::m2_dtos::BotMediaPreviewDto>,
    pub bot_dev_preview_media_type: String,
    pub bot_dev_status: Option<String>,
    pub bot_dev_loading: bool,
    pub bot_dev_transfer_candidates: Vec<(u64, String)>,
}

impl ActiveModalDialog {
    pub fn new(proxies: Vec<ProxyEndpointRecord>) -> Self {
        let palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        Self {
            kind: None,
            palette,
            language_id: "en".to_string(),
            active_field: ActiveTextField::Primary,
            primary_input: String::new(),
            secondary_input: String::new(),
            tertiary_input: String::new(),
            validation_error: None,
            poll_options: vec![String::new(), String::new()],
            poll_anonymous: true,
            poll_multiple: false,
            poll_quiz_mode: false,
            poll_correct_idx: 0,
            flag_a: true,
            flag_b: false,
            selected_members: Vec::new(),
            contacts_list: Vec::new(),
            call_logs: Vec::new(),
            calls_missed_only: false,
            proxies,
            new_proxy_kind: "MTProto".to_string(),
            target_lang: "English".to_string(),
            translated_text: None,
            crop_aspect: "Original".to_string(),
            rotation_deg: 0,
            brush_color: 0x40A7E3,
            media_spoiler: false,
            send_uncompressed: false,
            media_editor_confirm_discard: false,
            selected_report_reason: None,
            selected_privacy_rule: PrivacyRuleOption::Contacts,
            selected_wallpaper_id: "default_night".to_string(),
            iv_zoom_pct: 100,
            iv_serif: true,
            iv_sepia: false,
            stories: Vec::new(),
            story_slide_idx: 0,
            story_media_path: None,
            story_media_type: "photo".to_string(),
            story_privacy_mode: "contacts".to_string(),
            story_ttl_hours: 24,
            story_allow_user_ids: Vec::new(),
            privacy_allow_user_ids: Vec::new(),
            privacy_deny_user_ids: Vec::new(),
            export_status_path: None,
            forward_targets: Vec::new(),
            pending_outcome: None,
            poll_hide_results_until_close: false,
            poll_revoting_disabled: false,
            poll_shuffle_options: false,
            poll_close_period_secs: None,
            forward_silent: false,
            schedule_when_online: false,
            schedule_preset_mins: 60,
            schedule_repeat_secs: None,
            location_mode: 0,
            location_live_period_secs: 900,
            selected_tag_emoji: "⭐".to_string(),
            translate_loading: false,
            translate_error: None,
            translate_provider: None,
            translate_message_ctx: None,
            contacts_meta: Vec::new(),
            pending_peer_avatar_path: None,
            admin_member_tab: 0,
            admin_rights_mask: 0,
            admin_banned_mask: 0,
            admin_restrict_duration_secs: None,
            admin_slowmode_seconds: 0,
            admin_no_forwards: false,
            admin_is_forum: false,
            invite_usage_limit: None,
            invite_expire_secs: None,
            invite_request_needed: false,
            selected_transfer_user_id: None,
            topic_icon_color: 0x6FB9F0,
            topic_is_pinned: false,
            topic_is_closed: false,
            bot_dev_tab: 0,
            bot_dev_can_read_all_group_messages: false,
            bot_dev_rotated_token: None,
            bot_dev_confirm_rotate: false,
            bot_dev_lang_code: String::new(),
            bot_dev_localized_entries: Vec::new(),
            bot_dev_media_previews: Vec::new(),
            bot_dev_preview_media_type: "photo".to_string(),
            bot_dev_status: None,
            bot_dev_loading: false,
            bot_dev_transfer_candidates: Vec::new(),
        }
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }

    pub fn sync_contacts(&mut self, contacts: Vec<(String, String, String, u32, bool)>) {
        self.contacts_list = contacts;
    }

    pub fn sync_contacts_rich(&mut self, contacts: &[gpui_telegram_proto::contracts::auth::ContactDto]) {
        self.contacts_meta = contacts
            .iter()
            .map(|c| ContactModalRecord {
                user_id: c.user_id,
                first_name: c.first_name.clone(),
                last_name: c.last_name.clone().unwrap_or_default(),
                username: c.username.clone().unwrap_or_default(),
                phone: c.phone.clone().unwrap_or_default(),
                chat_id: c.chat_id,
            })
            .collect();
    }

    pub fn sync_calls(&mut self, calls: Vec<CallLogEntry>) {
        self.call_logs = calls;
    }

    pub fn sync_stories(&mut self, stories: Vec<StorySlideEntry>) {
        self.stories = stories;
        self.story_slide_idx = 0;
    }

    pub fn is_open(&self) -> bool {
        self.kind.is_some()
    }

    /// Returns true when the media editor has unsaved crop/rotation/spoiler/compression/caption edits.
    pub fn media_editor_is_dirty(&self) -> bool {
        let initial_caption = match &self.kind {
            Some(ModalDialogKind::MediaEditor { initial_caption, .. }) => initial_caption.as_str(),
            _ => "",
        };
        self.crop_aspect != "Original"
            || self.rotation_deg != 0
            || self.media_spoiler
            || self.send_uncompressed
            || self.primary_input != initial_caption
    }

    pub fn close(&mut self) {
        if matches!(
            self.kind,
            Some(
                ModalDialogKind::TransferOwnership { .. }
                    | ModalDialogKind::PasscodeSetup
                    | ModalDialogKind::BotDeveloperConsole { .. }
            )
        ) {
            self.primary_input.zeroize();
            self.secondary_input.zeroize();
            self.tertiary_input.zeroize();
        }
        if let Some(ref mut tok) = self.bot_dev_rotated_token {
            tok.zeroize();
        }
        self.bot_dev_rotated_token = None;
        self.bot_dev_confirm_rotate = false;
        self.bot_dev_status = None;
        self.bot_dev_loading = false;
        self.media_editor_confirm_discard = false;
        self.kind = None;
        self.validation_error = None;
        self.export_status_path = None;
        self.translate_loading = false;
        self.translate_error = None;
        self.translate_provider = None;
        self.translate_message_ctx = None;
        self.pending_peer_avatar_path = None;
        self.story_media_path = None;
        self.story_media_type = "photo".to_string();
        self.story_privacy_mode = "contacts".to_string();
        self.story_ttl_hours = 24;
        self.story_allow_user_ids.clear();
        self.privacy_allow_user_ids.clear();
        self.privacy_deny_user_ids.clear();
    }

    pub fn open(&mut self, kind: ModalDialogKind, forward_targets: Vec<(u64, String, String, u32)>) {
        self.forward_targets = forward_targets;
        self.active_field = ActiveTextField::Primary;
        self.validation_error = None;
        self.export_status_path = None;
        self.primary_input.clear();
        self.secondary_input.clear();
        self.tertiary_input.clear();
        match &kind {
            ModalDialogKind::NewGroup | ModalDialogKind::NewChannel => self.flag_a = true,
            ModalDialogKind::EditPeer { peer_title, peer_username, peer_bio, .. } => {
                self.primary_input = peer_title.clone();
                self.secondary_input = peer_username.clone();
                self.tertiary_input = peer_bio.clone();
                self.pending_peer_avatar_path = None;
            }
            ModalDialogKind::MediaEditor { initial_caption, .. } => {
                self.primary_input = initial_caption.clone();
                self.crop_aspect = "Original".to_string();
                self.rotation_deg = 0;
                self.media_spoiler = false;
                self.send_uncompressed = false;
                self.media_editor_confirm_discard = false;
            }
            ModalDialogKind::ConnectionProxy => self.secondary_input = "443".to_string(),
            ModalDialogKind::CreatePoll => {
                self.poll_options = vec![String::new(), String::new()];
                self.poll_hide_results_until_close = false;
                self.poll_revoting_disabled = false;
                self.poll_shuffle_options = false;
                self.poll_close_period_secs = None;
            }
            ModalDialogKind::ForwardMessages { .. } => {
                self.flag_a = true;
                self.flag_b = false;
                self.forward_silent = false;
            }
            ModalDialogKind::ScheduleMessage { text, .. } => {
                self.primary_input = "60".to_string();
                self.secondary_input = text.clone();
                self.schedule_when_online = false;
                self.schedule_preset_mins = 60;
                self.schedule_repeat_secs = None;
                self.flag_b = false;
            }
            ModalDialogKind::SendLocation => {
                self.primary_input = "37.7749".to_string();
                self.secondary_input = "-122.4194".to_string();
                self.tertiary_input.clear();
                self.location_mode = 0;
                self.location_live_period_secs = 900;
            }
            ModalDialogKind::CreateTodo => {
                self.poll_options = vec![String::new(), String::new()];
            }
            ModalDialogKind::AddSavedTag { .. } => {
                self.selected_tag_emoji = "⭐".to_string();
            }
            ModalDialogKind::CreateStickerSet => {
                self.tertiary_input = "✨".to_string();
            }
            ModalDialogKind::TranslateMessage { .. } => {
                self.translate_loading = true;
                self.translate_error = None;
                self.translate_provider = None;
                self.translated_text = None;
            }
            ModalDialogKind::EditMemberRights {
                current_admin_title,
                current_admin_rights,
                current_banned_rights,
                ..
            } => {
                self.primary_input = current_admin_title.clone();
                self.admin_member_tab = if *current_banned_rights != 0 && *current_admin_rights == 0 {
                    1
                } else {
                    0
                };
                self.admin_rights_mask = *current_admin_rights;
                self.admin_banned_mask = *current_banned_rights;
                self.admin_restrict_duration_secs = None;
            }
            ModalDialogKind::EditChatPermissions {
                default_banned_rights,
                slowmode_seconds,
                no_forwards,
                is_forum,
                ..
            } => {
                self.admin_banned_mask = *default_banned_rights;
                self.admin_slowmode_seconds = *slowmode_seconds;
                self.admin_no_forwards = *no_forwards;
                self.admin_is_forum = *is_forum;
            }
            ModalDialogKind::ManageInviteLinks { .. } => {
                self.invite_usage_limit = None;
                self.invite_expire_secs = None;
                self.invite_request_needed = false;
            }
            ModalDialogKind::JoinByInviteLink => {}
            ModalDialogKind::AdminLogViewer { search_query, .. } => {
                self.primary_input = search_query.clone();
            }
            ModalDialogKind::TransferOwnership { candidates, .. } => {
                self.selected_transfer_user_id = candidates.first().map(|(id, _)| *id);
            }
            ModalDialogKind::ManageForumTopic {
                initial_title,
                icon_color,
                is_pinned,
                is_closed,
                ..
            } => {
                self.primary_input = initial_title.clone();
                self.topic_icon_color = if *icon_color != 0 { *icon_color } else { 0x6FB9F0 };
                self.topic_is_pinned = *is_pinned;
                self.topic_is_closed = *is_closed;
            }
            ModalDialogKind::EditContact {
                first_name,
                last_name,
                phone,
                ..
            } => {
                self.primary_input = first_name.clone();
                self.secondary_input = last_name.clone();
                self.tertiary_input = phone.clone();
            }
            ModalDialogKind::BotDeveloperConsole { .. } => {
                self.bot_dev_tab = 0;
                if let Some(ref mut tok) = self.bot_dev_rotated_token {
                    tok.zeroize();
                }
                self.bot_dev_rotated_token = None;
                self.bot_dev_confirm_rotate = false;
                self.bot_dev_status = None;
                self.bot_dev_loading = false;
                self.bot_dev_preview_media_type = "photo".to_string();
                self.selected_transfer_user_id = self
                    .bot_dev_transfer_candidates
                    .first()
                    .map(|(id, _)| *id);
            }
            _ => {}
        }
        self.kind = Some(kind);
    }

    pub fn open_for_title(&mut self, title: &str, forward_targets: Vec<(u64, String, String, u32)>) {
        let low = title.to_ascii_lowercase();
        let kind = if low.contains("poll") {
            ModalDialogKind::CreatePoll
        } else if low.contains("forward") {
            ModalDialogKind::ForwardMessages { message_ids: Vec::new(), preview_snippet: String::new() }
        } else if low.contains("new group") {
            ModalDialogKind::NewGroup
        } else if low.contains("new channel") {
            ModalDialogKind::NewChannel
        } else if low.contains("edit") {
            ModalDialogKind::EditPeer {
                peer_title: title.to_string(),
                peer_username: String::new(),
                peer_bio: String::new(),
                is_channel: low.contains("channel"),
            }
        } else if low.contains("add contact") {
            ModalDialogKind::AddContact
        } else if low.contains("contact") {
            ModalDialogKind::Contacts
        } else if low.contains("call") {
            ModalDialogKind::CallsHistory
        } else if low.contains("proxy") || low.contains("connection") {
            ModalDialogKind::ConnectionProxy
        } else if low.contains("passcode") || low.contains("password") {
            ModalDialogKind::PasscodeSetup
        } else if low.contains("language") {
            ModalDialogKind::LanguagePicker
        } else if low.contains("background") || low.contains("wallpaper") {
            ModalDialogKind::BackgroundPicker { peer_name: None }
        } else if low.contains("privacy") {
            ModalDialogKind::EditPrivacy { category: title.to_string() }
        } else if low.contains("shortcut") || low.contains("key") {
            ModalDialogKind::ShortcutsLegend
        } else if low.contains("about") {
            ModalDialogKind::AboutTelegram
        } else {
            ModalDialogKind::InfoDocument { title: title.to_string(), body: title.to_string() }
        };
        self.open(kind, forward_targets);
    }

    /// Returns `true` when the active dialog renders an editable text input field.
    pub fn has_text_input(&self) -> bool {
        match self.kind.as_ref() {
            Some(
                ModalDialogKind::CreatePoll
                | ModalDialogKind::ForwardMessages { .. }
                | ModalDialogKind::NewGroup
                | ModalDialogKind::NewChannel
                | ModalDialogKind::Contacts
                | ModalDialogKind::AddContact
                | ModalDialogKind::ConnectionProxy
                | ModalDialogKind::MediaEditor { .. }
                | ModalDialogKind::ReportMessage { .. }
                | ModalDialogKind::PasscodeSetup
                | ModalDialogKind::LanguagePicker
                | ModalDialogKind::EditPeer { .. }
                | ModalDialogKind::ScheduleMessage { .. }
                | ModalDialogKind::SendLocation
                | ModalDialogKind::ShareContact
                | ModalDialogKind::CreateTodo
                | ModalDialogKind::AppendTodoItem { .. }
                | ModalDialogKind::AddSavedTag { .. }
                | ModalDialogKind::CreateStickerSet
                | ModalDialogKind::UploadGif
                | ModalDialogKind::EditMemberRights { .. }
                | ModalDialogKind::ManageInviteLinks { .. }
                | ModalDialogKind::JoinByInviteLink
                | ModalDialogKind::AdminLogViewer { .. }
                | ModalDialogKind::TransferOwnership { .. }
                | ModalDialogKind::ManageForumTopic { .. }
                | ModalDialogKind::EditContact { .. }
                | ModalDialogKind::CreateStory
                | ModalDialogKind::ChooseChatForInline { .. }
                | ModalDialogKind::ChooseRequestedPeer { .. }
                | ModalDialogKind::BotDeveloperConsole { .. },
            ) => true,
            Some(ModalDialogKind::StoriesViewer { .. }) => !self.stories.is_empty(),
            _ => false,
        }
    }

    pub fn active_field_text(&self) -> String {
        match self.active_field {
            ActiveTextField::Primary => self.primary_input.clone(),
            ActiveTextField::Secondary => self.secondary_input.clone(),
            ActiveTextField::Tertiary => self.tertiary_input.clone(),
            ActiveTextField::OptionIndex(idx) => self
                .poll_options
                .get(idx)
                .cloned()
                .unwrap_or_else(|| self.primary_input.clone()),
        }
    }

    pub fn clear_active_field(&mut self) {
        match self.active_field {
            ActiveTextField::Primary => self.primary_input.clear(),
            ActiveTextField::Secondary => self.secondary_input.clear(),
            ActiveTextField::Tertiary => self.tertiary_input.clear(),
            ActiveTextField::OptionIndex(idx) => {
                if let Some(opt) = self.poll_options.get_mut(idx) {
                    opt.clear();
                } else {
                    self.primary_input.clear();
                }
            }
        }
        self.validation_error = None;
    }

    pub fn set_active_field_text(&mut self, next: String) -> bool {
        if !self.has_text_input() {
            return false;
        }
        match self.active_field {
            ActiveTextField::Primary => self.primary_input = next,
            ActiveTextField::Secondary => self.secondary_input = next,
            ActiveTextField::Tertiary => self.tertiary_input = next,
            ActiveTextField::OptionIndex(idx) => {
                if let Some(opt) = self.poll_options.get_mut(idx) {
                    *opt = next;
                } else {
                    self.primary_input = next;
                }
            }
        }
        self.validation_error = None;
        true
    }

    pub fn handle_key_input(&mut self, key: &str, key_char: Option<&str>) -> bool {
        if self.kind.is_none() {
            return false;
        }
        if key == "escape" {
            self.close();
            return true;
        }
        if !self.has_text_input() {
            return false;
        }
        let target: &mut String = match self.active_field {
            ActiveTextField::Primary => &mut self.primary_input,
            ActiveTextField::Secondary => &mut self.secondary_input,
            ActiveTextField::Tertiary => &mut self.tertiary_input,
            ActiveTextField::OptionIndex(idx) => self.poll_options.get_mut(idx).unwrap_or(&mut self.primary_input),
        };
        if key == "backspace" {
            target.pop();
            self.validation_error = None;
            return true;
        }
        if key == "space" {
            target.push(' ');
            self.validation_error = None;
            return true;
        }
        if let Some(ch) = key_char.filter(|s| !s.chars().any(char::is_control)) {
            target.push_str(ch);
            self.validation_error = None;
            return true;
        }
        false
    }
}

impl Render for ActiveModalDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open() {
            return div().absolute().w(px(0.0)).h(px(0.0)).overflow_hidden().into_any_element();
        }
        render_dialog_overlay(self, |this| this, |this| this.close(), cx)
    }
}
