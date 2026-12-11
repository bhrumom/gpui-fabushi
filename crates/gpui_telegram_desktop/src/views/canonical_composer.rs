//! CanonicalComposer view component (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.4).
//!
//! Sub-components & Capabilities:
//! 1. Multi-line text input with IME safety state machine (`ImeSafetyMachine`).
//! 2. Voice hold-to-record gesture state machine (`VoiceGestureMachine`).
//! 3. Attachments drawer (`AttachmentsDrawer`).
//! 4. Formatting bar (`FormattingBar`).
//! 5. Emoji & sticker picker button.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::*;
use gpui::prelude::FluentBuilder;
use gpui_telegram_agent::opencode::AgentMode;
use gpui_telegram_client::net::hermes_client::HermesCommandDescriptor;
use opencode_core::{
    Attempt, Delivery, DraftJournal, DraftJournalError, FlushReason, QueueEffect,
};

use crate::app::session::send_as_peers::SendAsPeer;
use crate::theme::TdesktopThemePalette;
use crate::views::composer::attachments_drawer::ComposerAttachMiniApp;
use crate::views::composer::bot_keyboard::BotKeyboardButton;
use crate::views::composer::composer_ui::{
    render_composer_context_banner, render_text_input_strip_openbot_full,
    render_voice_recording_strip, ComposerBarAction, ComposerEditorScrollProps,
    ComposerModelSelectorInfo, PaintedComposerTextLayout, OPENBOT_COMPOSER_EDITOR_MAX_HEIGHT_PX,
    OPENBOT_COMPOSER_WRAP_THRESHOLD_PX,
};
use crate::views::composer::editor_state::ComposerEditorState;
use crate::views::stage::selectable_text::TextSelectionDragObserver;
use crate::views::composer::field_autocomplete::{AutocompleteType, MentionRow};
use crate::views::composer::popups_ui::{
    render_attachments_drawer_with_apps, render_formatting_toolbar, render_send_options_popup,
    ComposerOpenBotAddAction,
};
use crate::views::composer::prompt_queue_bar::{
    DispatchedQueueMutation, PromptQueueBar, QueueBarAction,
};
use crate::views::composer::workspace_mention::{
    detect_prompt_mode, parse_direct_shell_input, DirectShellRequest, DynamicSlashCommand,
    DynamicSlashRegistry, McpPromptSpec, MentionKind, PromptMode, ShellExecOutcome,
    WorkspaceMention, DEFAULT_DIRECT_SHELL_TIMEOUT_MS,
};
use crate::views::stage::view::controls::history_view_bot_menu_button::HistoryViewBotMenuButtonViewControls;
use crate::views::composer::selector_ui::render_tabbed_selector_popup;
use crate::views::composer::{
    AttachmentsDrawer, BotKeyboard, EmojiListWidget, FieldAutocomplete, FormattingBar,
    GifsListWidget, ImeSafetyMachine, KeyAction, StickersListWidget, TabbedSelector,
    VoiceGestureMachine,
};

pub const MIN_COMPOSER_HEIGHT: f32 = 44.0;
pub const MAX_COMPOSER_HEIGHT: f32 = 192.0;
pub const LINE_HEIGHT: f32 = 20.0;
pub const ACTION_BTN_WIDTH: f32 = 44.0;
pub const ACTION_BTN_HEIGHT: f32 = 46.0;
pub const OPENBOT_COMPOSER_PILL_HEIGHT: f32 = 48.0;
pub const OPENBOT_COMPOSER_EXPANDED_MIN_HEIGHT: f32 = 96.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HermesSlashOption {
    pub name: String,
    pub slash_name: String,
    pub aliases: Vec<String>,
    pub syntax: String,
    pub category: String,
    pub description: String,
    pub accepts_args: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotSlashCommandItem {
    pub command: String,
    pub description: String,
    pub bot_username: String,
    pub avatar_initials: String,
    pub avatar_color: u32,
}

fn slash_options_from_dynamic_commands(commands: &[DynamicSlashCommand]) -> Vec<HermesSlashOption> {
    let mut out = Vec::with_capacity(commands.len() + 16);
    for cmd in commands {
        out.push(HermesSlashOption {
            name: cmd.name.clone(),
            slash_name: cmd.slash_name.clone(),
            aliases: cmd.aliases.clone(),
            syntax: cmd.syntax.clone(),
            category: cmd.category.clone(),
            description: cmd.description.clone(),
            accepts_args: cmd.accepts_args,
        });
        for alias in &cmd.aliases {
            if alias == "?" || alias == "h" {
                continue;
            }
            out.push(HermesSlashOption {
                name: alias.clone(),
                slash_name: format!("/{alias}"),
                aliases: vec![cmd.name.clone()],
                syntax: format!("/{alias} (alias for {})", cmd.slash_name),
                category: cmd.category.clone(),
                description: cmd.description.clone(),
                accepts_args: cmd.accepts_args,
            });
        }
    }
    out
}

fn default_hermes_slash_commands() -> Vec<HermesSlashOption> {
    let registry = DynamicSlashRegistry::new();
    slash_options_from_dynamic_commands(&registry.all_commands())
}

pub fn extract_context_reference_badges(text: &str) -> Vec<(&'static str, String, u32)> {
    let mut badges = Vec::new();
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | ']' | '"' | '\''));
        if let Some(rest) = tok.strip_prefix("@file") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("FILE", tok.to_string(), MentionKind::File.badge_color()));
            }
        } else if let Some(rest) = tok.strip_prefix("@dir") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("DIR", tok.to_string(), MentionKind::Directory.badge_color()));
            }
        } else if let Some(rest) = tok.strip_prefix("@agent") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("AGENT", tok.to_string(), MentionKind::Agent.badge_color()));
            }
        } else if let Some(rest) = tok.strip_prefix("@skill") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("SKILL", tok.to_string(), MentionKind::Skill.badge_color()));
            }
        } else if let Some(rest) = tok.strip_prefix("@session") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("SESSION", tok.to_string(), MentionKind::Session.badge_color()));
            }
        } else if tok == "@diff" || tok == "@staged" || tok.starts_with("@git:") {
            badges.push(("GIT", tok.to_string(), 0xE67E22));
        } else if let Some(rest) = tok.strip_prefix("@url") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("URL", tok.to_string(), 0x9B51E0));
            }
        }
    }
    badges
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectorTabKind {
    Emoji,
    Stickers,
    Gifs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum ComposerTextDragMode {
    #[default]
    None,
    Char,
    Word(std::ops::Range<usize>),
    Line(std::ops::Range<usize>),
}

pub struct CanonicalComposer {
    pub ime_machine: ImeSafetyMachine,
    pub voice_gesture: VoiceGestureMachine,
    pub formatting_bar: FormattingBar,
    pub attachments_drawer: AttachmentsDrawer,
    pub is_emoji_picker_open: bool,
    pub is_formatting_open: bool,
    pub submitted_message: Option<String>,
    pub submitted_attachment: Option<String>,
    pub is_input_focused: bool,
    pub replying_to: Option<(u64, String, String)>,
    pub editing_message: Option<(u64, String)>,
    pub selector_tab: SelectorTabKind,
    pub palette: TdesktopThemePalette,
    pub lang_id: String,
    pub editor: ComposerEditorState,
    pub autocomplete: FieldAutocomplete,
    pub tabbed_selector: TabbedSelector,
    pub emoji_list: EmojiListWidget,
    pub stickers_list: StickersListWidget,
    pub gifs_list: GifsListWidget,
    pub focus_handle: Option<FocusHandle>,
    pub pending_send_silent: Option<String>,
    pub pending_schedule_message: Option<String>,
    pub pending_edit_commit: Option<(u64, String)>,
    pub pending_attached_files: Option<Vec<PathBuf>>,
    pub pending_attached_caption: Option<String>,
    pub voice_press_started_at: Option<std::time::Instant>,
    pub pending_send_sticker_emoji: Option<String>,
    pub pending_send_dice: Option<String>,
    pub pending_send_gif: Option<(u64, String)>,
    pub pending_open_poll_modal: bool,
    pub pending_open_location_modal: bool,
    pub pending_open_contact_modal: bool,
    pub hermes_commands: Vec<HermesSlashOption>,
    pub hermes_ac_visible: bool,
    pub hermes_ac_matches: Vec<HermesSlashOption>,
    pub hermes_ac_selected: usize,
    pub hermes_slash_enabled: bool,
    pub(crate) hermes_ac_pinned_by_button: bool,
    pub bot_slash_commands: Vec<BotSlashCommandItem>,
    /// Global `/slash` commands contributed by active installed `.fapp` packages (e.g. `/dharma`, `/zen`).
    pub fapp_slash_commands: Vec<BotSlashCommandItem>,
    pub append_bot_username_on_slash: bool,
    pub bot_ac_visible: bool,
    pub bot_ac_matches: Vec<BotSlashCommandItem>,
    pub bot_ac_selected: usize,
    pub(crate) bot_ac_pinned_by_button: bool,
    // M5 Part 2: Live Inline `@bot <query>` popup state (TD-F69)
    pub inline_bot_query_active: Option<(String, String)>,
    pub inline_bot_loading: bool,
    pub inline_bot_query_id: Option<String>,
    pub inline_bot_results: Vec<gpui_telegram_client::net::m2_dtos::InlineBotResultItemDto>,
    pub inline_bot_next_offset: Option<String>,
    pub inline_bot_switch_pm: Option<(String, Option<String>)>,
    pub inline_bot_selected: usize,
    pub pending_inline_bot_fetch: Option<(String, String, Option<String>)>,
    pub pending_inline_bot_choose: Option<(
        String,
        Option<String>,
        String,
        gpui_telegram_client::net::m2_dtos::InlineBotResultItemDto,
    )>,
    pub pending_inline_bot_switch_pm: Option<(String, Option<String>)>,
    pub bot_dollar_items: Vec<crate::views::drawer::BotFusionDollarCandidate>,
    pub dollar_ac_visible: bool,
    pub dollar_ac_matches: Vec<crate::views::drawer::BotFusionDollarCandidate>,
    pub dollar_ac_selected: usize,
    pub context_ref_hint_open: bool,
    pub send_on_enter: bool,
    pub suggest_stickers_by_emoji: bool,
    pub loop_animated_stickers: bool,
    pub attach_mini_apps: Vec<ComposerAttachMiniApp>,
    pub current_peer_type_mask: u8,
    pub bot_menu_controls: HistoryViewBotMenuButtonViewControls,
    pub bot_menu_entity: Option<Entity<HistoryViewBotMenuButtonViewControls>>,
    pub pending_launch_miniapp: Option<(u64, String, String, String)>,
    pub bot_keyboard: BotKeyboard,
    pub is_bot_keyboard_open: bool,
    pub pending_bot_keyboard_press: Option<BotKeyboardButton>,
    pub send_as_options: Vec<SendAsPeer>,
    pub selected_send_as_peer_id: Option<u64>,
    pub compose_placeholder_override: Option<String>,
    pub compose_send_disabled: bool,
    pub is_compose_isolated: bool,
    // M3 OpenBot composer state (UI-F12 / UI-F13)
    pub is_agent_busy: bool,
    pub pending_openbot_add_action: Option<ComposerOpenBotAddAction>,
    pub pending_stop_active_turn: bool,
    pub pending_live_voice_start: bool,
    // Inline model selector + Muse side-chat placeholder state
    pub model_selector_visible: bool,
    pub active_model_label: String,
    pub active_thinking_effort: String,
    pub provider_connected: bool,
    pub model_picker_open: bool,
    pub pending_toggle_model_picker: bool,
    pub pending_open_ai_providers_settings: bool,
    pub side_chat_title_placeholder: Option<String>,
    // OpenBot context utilization ring & compaction notice state
    pub context_usage: Option<crate::views::openbot::ContextUsageViewModel>,
    pub context_popover_open: bool,
    pub dismissed_compaction_id: Option<String>,
    pub pending_toggle_context_popover: bool,
    pub compaction_tick_gen: u64,
    // Multiline wrapping & scrollable input state (OpenBot composer parity)
    pub editor_scroll_handle: ScrollHandle,
    pub measured_editor_width: Rc<Cell<f32>>,
    pub measured_editor_height: Rc<Cell<f32>>,
    pub(crate) painted_text_layout: Rc<RefCell<Option<PaintedComposerTextLayout>>>,
    pub(crate) text_selection_dragging_flag: Rc<Cell<bool>>,
    pub(crate) text_drag_mode: ComposerTextDragMode,
    pub wrapped_expanded_sticky: bool,
    pub(crate) last_caret_scroll_sig: (usize, usize, usize),
    // M4 Composer Parity: typed Sticker/GIF, Todo, Sticker/GIF hydration, media spoiler & invert_caption
    pub pending_send_sticker_typed: Option<crate::views::composer::selector_ui::PendingStickerSend>,
    pub pending_send_gif_typed: Option<crate::views::composer::selector_ui::PendingGifSend>,
    pub pending_open_todo_modal: bool,
    pub pending_refresh_stickers: Option<Option<String>>,
    pub pending_install_sticker_set: Option<(String, bool)>,
    pub pending_open_create_sticker_set_modal: bool,
    pub pending_refresh_gifs: Option<String>,
    pub pending_open_upload_gif_modal: bool,
    pub pending_open_schedule_modal: Option<String>,
    pub attachment_media_spoiler: bool,
    pub attachment_invert_caption: bool,
    // OC-M6 (`OC-F33`): Prompt Queue/Steer, AgentMode (Build/Plan/Explore), !cmd Direct Shell & DraftJournal
    pub prompt_queue: PromptQueueBar,
    pub agent_mode: AgentMode,
    pub pending_agent_mode_change: Option<AgentMode>,
    pub prompt_mode: PromptMode,
    pub workspace_root: Option<PathBuf>,
    pub pending_direct_shell: Option<DirectShellRequest>,
    pub last_shell_outcome: Option<ShellExecOutcome>,
    pub draft_journal: Option<DraftJournal>,
    pub active_draft_chat_key: String,
}

impl CanonicalComposer {
    pub fn new() -> Self {
        Self {
            ime_machine: ImeSafetyMachine::new(),
            voice_gesture: VoiceGestureMachine::new(),
            formatting_bar: FormattingBar::new(),
            attachments_drawer: AttachmentsDrawer::new(),
            is_emoji_picker_open: false,
            is_formatting_open: false,
            submitted_message: None,
            submitted_attachment: None,
            is_input_focused: true,
            replying_to: None,
            editing_message: None,
            selector_tab: SelectorTabKind::Emoji,
            palette: TdesktopThemePalette::default(),
            lang_id: "en".to_string(),
            editor: ComposerEditorState::new(),
            autocomplete: FieldAutocomplete::new(),
            tabbed_selector: TabbedSelector::new(),
            emoji_list: EmojiListWidget::new(),
            stickers_list: StickersListWidget::new(),
            gifs_list: GifsListWidget::new(),
            focus_handle: None,
            pending_send_silent: None,
            pending_schedule_message: None,
            pending_edit_commit: None,
            pending_attached_files: None,
            pending_attached_caption: None,
            voice_press_started_at: None,
            pending_send_sticker_emoji: None,
            pending_send_dice: None,
            pending_send_gif: None,
            pending_open_poll_modal: false,
            pending_open_location_modal: false,
            pending_open_contact_modal: false,
            hermes_commands: default_hermes_slash_commands(),
            hermes_ac_visible: false,
            hermes_ac_matches: Vec::new(),
            hermes_ac_selected: 0,
            hermes_slash_enabled: false,
            hermes_ac_pinned_by_button: false,
            bot_slash_commands: Vec::new(),
            fapp_slash_commands: Vec::new(),
            append_bot_username_on_slash: false,
            bot_ac_visible: false,
            bot_ac_matches: Vec::new(),
            bot_ac_selected: 0,
            bot_ac_pinned_by_button: false,
            inline_bot_query_active: None,
            inline_bot_loading: false,
            inline_bot_query_id: None,
            inline_bot_results: Vec::new(),
            inline_bot_next_offset: None,
            inline_bot_switch_pm: None,
            inline_bot_selected: 0,
            pending_inline_bot_fetch: None,
            pending_inline_bot_choose: None,
            pending_inline_bot_switch_pm: None,
            bot_dollar_items: Vec::new(),
            dollar_ac_visible: false,
            dollar_ac_matches: Vec::new(),
            dollar_ac_selected: 0,
            context_ref_hint_open: false,
            send_on_enter: true,
            suggest_stickers_by_emoji: true,
            loop_animated_stickers: true,
            attach_mini_apps: Vec::new(),
            current_peer_type_mask: 0,
            bot_menu_controls: HistoryViewBotMenuButtonViewControls::new(),
            bot_menu_entity: None,
            pending_launch_miniapp: None,
            bot_keyboard: BotKeyboard::new(),
            is_bot_keyboard_open: false,
            pending_bot_keyboard_press: None,
            send_as_options: Vec::new(),
            selected_send_as_peer_id: None,
            compose_placeholder_override: None,
            compose_send_disabled: false,
            is_compose_isolated: false,
            is_agent_busy: false,
            pending_openbot_add_action: None,
            pending_stop_active_turn: false,
            pending_live_voice_start: false,
            model_selector_visible: false,
            active_model_label: String::new(),
            active_thinking_effort: String::new(),
            provider_connected: false,
            model_picker_open: false,
            pending_toggle_model_picker: false,
            pending_open_ai_providers_settings: false,
            side_chat_title_placeholder: None,
            context_usage: None,
            context_popover_open: false,
            dismissed_compaction_id: None,
            pending_toggle_context_popover: false,
            compaction_tick_gen: 0,
            editor_scroll_handle: ScrollHandle::new(),
            measured_editor_width: Rc::new(Cell::new(0.0)),
            measured_editor_height: Rc::new(Cell::new(0.0)),
            painted_text_layout: Rc::new(RefCell::new(None)),
            text_selection_dragging_flag: Rc::new(Cell::new(false)),
            text_drag_mode: ComposerTextDragMode::None,
            wrapped_expanded_sticky: false,
            last_caret_scroll_sig: (0, 0, 0),
            pending_send_sticker_typed: None,
            pending_send_gif_typed: None,
            pending_open_todo_modal: false,
            pending_refresh_stickers: None,
            pending_install_sticker_set: None,
            pending_open_create_sticker_set_modal: false,
            pending_refresh_gifs: None,
            pending_open_upload_gif_modal: false,
            pending_open_schedule_modal: None,
            attachment_media_spoiler: false,
            attachment_invert_caption: false,
            prompt_queue: PromptQueueBar::new(),
            agent_mode: AgentMode::Build,
            pending_agent_mode_change: None,
            prompt_mode: PromptMode::Chat,
            workspace_root: None,
            pending_direct_shell: None,
            last_shell_outcome: None,
            draft_journal: None,
            active_draft_chat_key: "default".to_string(),
        }
    }

    pub fn set_agent_busy(&mut self, busy: bool) {
        self.is_agent_busy = busy;
    }

    pub fn set_context_usage(
        &mut self,
        usage: Option<crate::views::openbot::ContextUsageViewModel>,
        popover_open: bool,
    ) {
        let new_id = usage.as_ref().and_then(|u| u.compaction_id.as_deref());
        if self.dismissed_compaction_id.as_deref() != new_id {
            if let Some(ref u) = usage {
                if u.compacting {
                    self.dismissed_compaction_id = None;
                }
            }
        }
        self.context_usage = usage;
        self.context_popover_open = popover_open;
    }

    /// Drives the 120ms spinning radial ring / progress animation while compacting,
    /// and schedules a clean post-completion repaint so OpenBot's 2-second green done hold
    /// disappears on schedule without requiring user pointer activity.
    pub fn start_compaction_animation(&mut self, cx: &mut Context<Self>) {
        self.compaction_tick_gen = self.compaction_tick_gen.wrapping_add(1);
        let tick_gen = self.compaction_tick_gen;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let next_wait_ms = weak
                    .read_with(app, |this, _| {
                        if this.compaction_tick_gen != tick_gen {
                            return None;
                        }
                        let u = this.context_usage.as_ref()?;
                        if u.compacting {
                            return Some(120u64);
                        }
                        if u.compaction_status
                            == Some(gpui_telegram_agent::ContextCompactionStatus::Completed)
                        {
                            if let Some(fin) = u.compaction_finished_at_ms {
                                let now = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis() as u64)
                                    .unwrap_or(0);
                                let end = fin.saturating_add(
                                    crate::views::openbot::COMPACTION_DONE_HOLD_MS + 120,
                                );
                                if now < end {
                                    return Some((end - now).min(2400));
                                }
                            }
                        }
                        None
                    })
                    .ok()
                    .flatten();
                let Some(wait_ms) = next_wait_ms else {
                    break;
                };
                app.background_executor()
                    .timer(std::time::Duration::from_millis(wait_ms))
                    .await;
                let still_active = weak
                    .update(app, |this, cx| {
                        if this.compaction_tick_gen != tick_gen {
                            return false;
                        }
                        cx.notify();
                        this.context_usage.as_ref().is_some_and(|u| u.compacting)
                    })
                    .unwrap_or(false);
                if !still_active && wait_ms > 120 {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn take_toggle_context_popover(&mut self) -> bool {
        std::mem::take(&mut self.pending_toggle_context_popover)
    }

    pub fn sync_model_selector(
        &mut self,
        visible: bool,
        model_label: impl Into<String>,
        thinking_effort: impl Into<String>,
        provider_connected: bool,
        picker_open: bool,
    ) {
        self.model_selector_visible = visible;
        self.active_model_label = model_label.into();
        self.active_thinking_effort = thinking_effort.into();
        self.provider_connected = provider_connected;
        self.model_picker_open = picker_open;
    }

    pub fn set_side_chat_placeholder(&mut self, side_chat_title: Option<String>) {
        self.side_chat_title_placeholder = side_chat_title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    pub fn take_toggle_model_picker(&mut self) -> bool {
        std::mem::take(&mut self.pending_toggle_model_picker)
    }

    pub fn take_open_ai_providers_settings(&mut self) -> bool {
        std::mem::take(&mut self.pending_open_ai_providers_settings)
    }

    pub fn take_openbot_add_action(&mut self) -> Option<ComposerOpenBotAddAction> {
        self.pending_openbot_add_action.take()
    }

    pub fn take_stop_active_turn(&mut self) -> bool {
        std::mem::take(&mut self.pending_stop_active_turn)
    }

    pub fn take_live_voice_start(&mut self) -> bool {
        std::mem::take(&mut self.pending_live_voice_start)
    }

    /// Overrides the composer input placeholder (e.g. `"发消息给 A、B 和 C"` in `NewChatBar` compose mode).
    pub fn set_compose_placeholder_override(&mut self, placeholder: Option<String>) {
        self.compose_placeholder_override = placeholder.filter(|s| !s.trim().is_empty());
    }

    /// Disables and dims the primary send CTA (e.g. when 0 recipients are selected or group creation is in flight).
    pub fn set_compose_send_disabled(&mut self, disabled: bool) {
        self.compose_send_disabled = disabled;
    }

    /// Populates live `@mention` autocomplete candidates for the active chat/group.
    pub fn set_mention_candidates(&mut self, rows: Vec<MentionRow>) {
        self.autocomplete.set_mention_candidates(rows);
    }

    /// Populates live `@mention` autocomplete candidates with explicit role badge hints.
    pub fn set_mention_candidates_with_roles(&mut self, rows: Vec<(MentionRow, Option<String>)>) {
        self.autocomplete.set_mention_candidates_with_roles(rows);
    }

    pub fn set_send_as_options(&mut self, options: Vec<SendAsPeer>, chosen_id: Option<u64>) {
        if self.is_compose_isolated {
            return;
        }
        self.send_as_options = options;
        self.selected_send_as_peer_id = chosen_id.filter(|id| {
            self.send_as_options.iter().any(|p| p.peer_id == *id)
        }).or_else(|| self.send_as_options.first().map(|p| p.peer_id));
    }

    pub fn cycle_send_as_peer(&mut self) -> Option<u64> {
        if self.send_as_options.is_empty() {
            return None;
        }
        let cur_idx = self
            .selected_send_as_peer_id
            .and_then(|id| self.send_as_options.iter().position(|p| p.peer_id == id))
            .unwrap_or(0);
        let next_idx = (cur_idx + 1) % self.send_as_options.len();
        let next_id = self.send_as_options[next_idx].peer_id;
        self.selected_send_as_peer_id = Some(next_id);
        Some(next_id)
    }

    pub fn active_send_as_label(&self) -> Option<&str> {
        if self.send_as_options.len() <= 1 {
            return None;
        }
        let target_id = self.selected_send_as_peer_id?;
        self.send_as_options
            .iter()
            .find(|p| p.peer_id == target_id)
            .map(|p| p.title.as_str())
    }

    pub fn ensure_bot_menu_entity(&mut self, cx: &mut Context<Self>) -> Entity<HistoryViewBotMenuButtonViewControls> {
        if let Some(ent) = self.bot_menu_entity.clone() {
            return ent;
        }
        let bot_id = self.bot_menu_controls.bot_id;
        let bot_username = self.bot_menu_controls.bot_username.clone();
        let text = self.bot_menu_controls.text.clone();
        let url = self.bot_menu_controls.menu_url.clone();
        let is_active = self.bot_menu_controls.is_active;
        let mode = self.bot_menu_controls.mode;
        let accent = self.palette.accent;
        let ent = cx.new(|_| {
            let mut ctrl = HistoryViewBotMenuButtonViewControls::new();
            ctrl.accent_color = accent;
            if is_active {
                if mode == crate::views::stage::view::controls::history_view_bot_menu_button::BotMenuButtonMode::Commands {
                    ctrl.set_commands_menu(bot_id, bot_username, text);
                } else {
                    ctrl.set_bot_menu(bot_id, bot_username, text, url);
                }
            }
            ctrl
        });
        cx.observe(&ent, |comp: &mut CanonicalComposer, e: Entity<HistoryViewBotMenuButtonViewControls>, cx: &mut Context<CanonicalComposer>| {
            let (launch, toggle_cmds) = e.update(cx, |m, _| (m.take_launch(), m.take_toggle_commands()));
            if let Some(launch) = launch {
                comp.pending_launch_miniapp = Some(launch);
                cx.notify();
            }
            if toggle_cmds {
                comp.toggle_bot_commands_popup();
                cx.notify();
            }
        }).detach();
        self.bot_menu_entity = Some(ent.clone());
        ent
    }

    pub fn set_bot_menu(
        &mut self,
        bot_id: u64,
        bot_username: impl Into<String>,
        text: impl Into<String>,
        menu_url: impl Into<String>,
    ) {
        if self.is_compose_isolated {
            return;
        }
        self.bot_menu_controls.accent_color = self.palette.accent;
        self.bot_menu_controls.set_bot_menu(bot_id, bot_username, text, menu_url);
        self.sync_bot_menu_compact_state(None);
    }

    pub fn set_bot_commands_menu(
        &mut self,
        bot_id: u64,
        bot_username: impl Into<String>,
        text: impl Into<String>,
    ) {
        if self.is_compose_isolated {
            return;
        }
        self.bot_menu_controls.accent_color = self.palette.accent;
        self.bot_menu_controls.set_commands_menu(bot_id, bot_username, text);
        self.sync_bot_menu_compact_state(None);
    }

    pub fn sync_bot_menu_with_cx(
        &mut self,
        bot_id: u64,
        bot_username: String,
        text: String,
        menu_url: String,
        cx: &mut Context<Self>,
    ) {
        if self.is_compose_isolated {
            return;
        }
        self.set_bot_menu(bot_id, bot_username.clone(), text.clone(), menu_url.clone());
        let accent = self.palette.accent;
        let is_small = self.bot_menu_controls.is_small;
        let ent = self.ensure_bot_menu_entity(cx);
        ent.update(cx, |ctrl, c_cx| {
            ctrl.accent_color = accent;
            ctrl.set_bot_menu(bot_id, bot_username, text, menu_url);
            if ctrl.is_small != is_small {
                let lbl = ctrl.text.clone();
                ctrl.refresh(lbl, is_small);
            }
            c_cx.notify();
        });
    }

    pub fn sync_bot_commands_menu_with_cx(
        &mut self,
        bot_id: u64,
        bot_username: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self.is_compose_isolated {
            return;
        }
        self.set_bot_commands_menu(bot_id, bot_username.clone(), text.clone());
        let accent = self.palette.accent;
        let is_small = self.bot_menu_controls.is_small;
        let ent = self.ensure_bot_menu_entity(cx);
        ent.update(cx, |ctrl, c_cx| {
            ctrl.accent_color = accent;
            ctrl.set_commands_menu(bot_id, bot_username, text);
            if ctrl.is_small != is_small {
                let lbl = ctrl.text.clone();
                ctrl.refresh(lbl, is_small);
            }
            c_cx.notify();
        });
    }

    pub fn clear_bot_menu(&mut self, cx: Option<&mut Context<Self>>) {
        self.bot_menu_controls.clear_bot_menu();
        if let (Some(ent), Some(c_cx)) = (self.bot_menu_entity.clone(), cx) {
            ent.update(c_cx, |ctrl, ctrl_cx| {
                ctrl.clear_bot_menu();
                ctrl_cx.notify();
            });
        }
    }

    pub(crate) fn clear_bot_menu_without_notify(&mut self, cx: &mut App) {
        self.bot_menu_controls.clear_bot_menu();
        if let Some(ent) = self.bot_menu_entity.clone() {
            ent.update(cx, |ctrl, _| {
                ctrl.clear_bot_menu();
            });
        }
    }

    pub fn sync_bot_menu_compact_state(&mut self, cx: Option<&mut Context<Self>>) {
        let should_be_small = !self.ime_machine.text().is_empty()
            || self
                .ime_machine
                .preedit_text()
                .is_some_and(|p| !p.is_empty());
        if !self.bot_menu_controls.is_active {
            return;
        }
        let label = self.bot_menu_controls.text.clone();
        if self.bot_menu_controls.is_small != should_be_small {
            self.bot_menu_controls.refresh(label.clone(), should_be_small);
        }
        if let (Some(ent), Some(c_cx)) = (self.bot_menu_entity.clone(), cx) {
            ent.update(c_cx, |ctrl, ctrl_cx| {
                if ctrl.is_small != should_be_small {
                    ctrl.refresh(label.clone(), should_be_small);
                    ctrl_cx.notify();
                }
            });
        }
    }

    pub fn set_bot_reply_keyboard(
        &mut self,
        rows: Vec<Vec<BotKeyboardButton>>,
        flags_mask: u32,
        placeholder: Option<String>,
    ) {
        if self.is_compose_isolated {
            return;
        }
        if rows.is_empty() {
            self.clear_bot_reply_keyboard();
        } else {
            self.bot_keyboard.set_markup(rows, flags_mask, placeholder);
            self.is_bot_keyboard_open = true;
            self.pending_bot_keyboard_press = None;
        }
    }

    pub fn clear_bot_reply_keyboard(&mut self) {
        self.bot_keyboard.clear();
        self.is_bot_keyboard_open = false;
        self.pending_bot_keyboard_press = None;
    }

    pub fn toggle_bot_keyboard(&mut self) {
        if self.bot_keyboard.has_markup() {
            self.is_bot_keyboard_open = !self.is_bot_keyboard_open;
        } else {
            self.is_bot_keyboard_open = false;
        }
    }

    pub fn take_bot_keyboard_press(&mut self) -> Option<BotKeyboardButton> {
        self.pending_bot_keyboard_press.take()
    }

    /// Resets per-chat state when entering `+` New Chat / group compose picker or creation modals
    /// so no prior bot's Mini App menu button, slash commands, reply/edit context, attachments,
    /// mention candidates, send-as peer, or draft text leaks into the picker.
    pub fn reset_for_compose_picker(&mut self, cx: Option<&mut Context<Self>>) {
        let _ = self.flush_draft_journal(FlushReason::SessionEnd);
        self.clear_bot_menu(cx);
        self.clear_bot_slash_commands();
        self.set_hermes_slash_enabled(false);
        self.hermes_ac_pinned_by_button = false;
        self.cancel_reply_or_edit();
        self.set_send_as_options(Vec::new(), None);
        self.editor.attachments.clear();
        self.submitted_attachment = None;
        self.pending_attached_files = None;
        self.pending_attached_caption = None;
        self.voice_press_started_at = None;
        self.editor.send_options_open = false;
        self.editor.send_silent = false;
        self.editor.scheduled_at_secs = None;
        self.editor.selector_search_focused = false;
        self.editor.undo_stack.clear();
        self.editor.redo_stack.clear();
        self.autocomplete.mention_rows.clear();
        self.autocomplete.all_mention_candidates.clear();
        self.autocomplete.mention_role_hints.clear();
        self.clear();
        self.attachments_drawer.close();
        self.is_emoji_picker_open = false;
        self.is_formatting_open = false;
        self.formatting_bar.is_visible = false;
        self.context_ref_hint_open = false;
        self.voice_gesture.cancel();
        self.pending_launch_miniapp = None;
        self.clear_bot_reply_keyboard();
        self.clear_inline_bot_state();
        self.append_bot_username_on_slash = false;
        self.is_input_focused = false;
        self.is_compose_isolated = true;
    }

    pub fn clear_inline_bot_state(&mut self) {
        self.inline_bot_query_active = None;
        self.inline_bot_loading = false;
        self.inline_bot_query_id = None;
        self.inline_bot_results.clear();
        self.inline_bot_next_offset = None;
        self.inline_bot_switch_pm = None;
        self.inline_bot_selected = 0;
        self.pending_inline_bot_fetch = None;
    }

    pub fn apply_inline_bot_results(
        &mut self,
        bot_username: &str,
        query: &str,
        resp: gpui_telegram_client::net::m2_dtos::InlineBotQueryResponseDto,
        append: bool,
    ) {
        let matches_active = self.inline_bot_query_active.as_ref().is_some_and(|(b, q)| {
            b.eq_ignore_ascii_case(bot_username) && q == query
        });
        if !matches_active {
            return;
        }
        self.inline_bot_loading = false;
        self.inline_bot_query_id = (!resp.query_id.trim().is_empty()).then_some(resp.query_id);
        self.inline_bot_next_offset = resp.next_offset.filter(|s| !s.trim().is_empty());
        let switch_pm = resp
            .switch_pm_text
            .filter(|s| !s.trim().is_empty())
            .map(|t| (t, resp.switch_pm_parameter.clone()))
            .or_else(|| {
                resp.button.as_ref().and_then(|btn| {
                    let text = btn.get("text")?.as_str()?.trim();
                    if text.is_empty() {
                        return None;
                    }
                    let param = btn
                        .get("start_parameter")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string)
                        .or_else(|| {
                            btn.get("web_app")
                                .and_then(|w| w.get("url"))
                                .and_then(|v| v.as_str())
                                .map(|u| format!("web_app:{u}"))
                        });
                    Some((text.to_string(), param))
                })
            });
        self.inline_bot_switch_pm = switch_pm;
        if append {
            for item in resp.results {
                if !self.inline_bot_results.iter().any(|e| e.id == item.id) {
                    self.inline_bot_results.push(item);
                }
            }
        } else {
            self.inline_bot_results = resp.results;
            self.inline_bot_selected = 0;
        }
    }

    pub fn set_attach_mini_apps(&mut self, apps: Vec<ComposerAttachMiniApp>, peer_type_mask: u8) {
        self.attach_mini_apps = apps;
        self.current_peer_type_mask = peer_type_mask;
    }

    pub fn take_launch_miniapp(&mut self) -> Option<(u64, String, String, String)> {
        self.pending_launch_miniapp.take()
    }

    pub fn prefill_inline_bot_query(&mut self, bot_username: &str, query: &str) {
        let uname = bot_username.trim().trim_start_matches('@');
        let prefill = if query.trim().is_empty() {
            format!("@{} ", uname)
        } else {
            format!("@{} {} ", uname, query.trim())
        };
        self.set_text(prefill);
        self.is_input_focused = true;
        self.sync_autocomplete();
    }

    pub fn set_hermes_commands(&mut self, descriptors: Vec<HermesCommandDescriptor>) {
        if descriptors.is_empty() {
            return;
        }
        self.hermes_commands = descriptors
            .into_iter()
            .map(|d| HermesSlashOption {
                name: d.name,
                slash_name: d.slash_name,
                aliases: d.aliases,
                syntax: d.syntax,
                category: d.category,
                description: d.description,
                accepts_args: d.accepts_args,
            })
            .collect();
        self.sync_autocomplete();
    }

    pub fn set_bot_slash_commands(&mut self, commands: Vec<BotSlashCommandItem>) {
        if self.is_compose_isolated {
            return;
        }
        self.bot_slash_commands = commands;
        self.bot_ac_visible = false;
        self.bot_ac_matches.clear();
        self.bot_ac_selected = 0;
        self.bot_ac_pinned_by_button = false;
        self.sync_autocomplete();
    }

    pub fn clear_bot_slash_commands(&mut self) {
        self.bot_slash_commands.clear();
        self.bot_ac_visible = false;
        self.bot_ac_matches.clear();
        self.bot_ac_selected = 0;
        self.bot_ac_pinned_by_button = false;
        self.sync_autocomplete();
    }

    /// Registers global `/slash` commands contributed by installed `.fapp` packages.
    pub fn set_fapp_slash_commands(&mut self, commands: Vec<BotSlashCommandItem>) {
        if self.is_compose_isolated {
            return;
        }
        self.fapp_slash_commands = commands;
        self.sync_autocomplete();
    }

    pub fn clear_fapp_slash_commands(&mut self) {
        self.fapp_slash_commands.clear();
        self.sync_autocomplete();
    }

    pub fn set_bot_dollar_candidates(
        &mut self,
        items: Vec<crate::views::drawer::BotFusionDollarCandidate>,
    ) {
        if self.is_compose_isolated {
            return;
        }
        self.bot_dollar_items = items;
        self.sync_autocomplete();
    }

    pub fn clear_bot_dollar_candidates(&mut self) {
        self.bot_dollar_items.clear();
        self.dollar_ac_visible = false;
        self.dollar_ac_matches.clear();
        self.dollar_ac_selected = 0;
    }

    pub fn open_dollar_picker(&mut self) {
        if self.bot_dollar_items.is_empty() {
            return;
        }
        let cur_text = self.text().to_string();
        if !cur_text.ends_with('$') {
            if !cur_text.is_empty() && !cur_text.ends_with(' ') {
                self.editor.insert_at_cursor(&mut self.ime_machine, " $");
            } else {
                self.editor.insert_at_cursor(&mut self.ime_machine, "$");
            }
        }
        self.is_input_focused = true;
        self.sync_autocomplete();
    }

    pub fn set_hermes_slash_enabled(&mut self, enabled: bool) {
        if self.is_compose_isolated && enabled {
            return;
        }
        self.hermes_slash_enabled = enabled;
        self.autocomplete.set_workspace_mentions_enabled(enabled);
        self.autocomplete.set_dynamic_slash_enabled(enabled);
        if !enabled {
            self.hermes_ac_visible = false;
            self.hermes_ac_matches.clear();
            self.hermes_ac_selected = 0;
            self.hermes_ac_pinned_by_button = false;
        }
        self.sync_autocomplete();
    }

    pub fn toggle_bot_commands_popup(&mut self) {
        if !self.bot_slash_commands.is_empty() {
            if self.bot_ac_visible {
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_selected = 0;
                self.bot_ac_pinned_by_button = false;
            } else {
                self.bot_ac_matches = self.bot_slash_commands.clone();
                self.bot_ac_selected = 0;
                self.bot_ac_visible = true;
                self.bot_ac_pinned_by_button = true;
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
                self.autocomplete.hide();
                self.is_input_focused = true;
            }
            return;
        }

        self.bot_ac_visible = false;
        self.bot_ac_matches.clear();
        self.bot_ac_pinned_by_button = false;

        if self.hermes_slash_enabled && !self.hermes_commands.is_empty() {
            if self.hermes_ac_visible {
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_selected = 0;
                self.hermes_ac_pinned_by_button = false;
            } else {
                self.hermes_ac_matches = self.hermes_commands.clone();
                self.hermes_ac_selected = 0;
                self.hermes_ac_visible = true;
                self.hermes_ac_pinned_by_button = true;
                self.autocomplete.hide();
                self.is_input_focused = true;
            }
        } else {
            self.hermes_ac_visible = false;
            self.hermes_ac_matches.clear();
            self.hermes_ac_selected = 0;
            self.hermes_ac_pinned_by_button = false;
        }
    }

    pub fn begin_reply(&mut self, msg_id: u64, sender_name: String, snippet: String) {
        self.editing_message = None;
        self.replying_to = Some((msg_id, sender_name, snippet));
    }

    pub fn begin_edit(&mut self, msg_id: u64, existing_text: String) {
        self.replying_to = None;
        self.editing_message = Some((msg_id, existing_text));
    }

    pub fn cancel_reply_or_edit(&mut self) {
        self.replying_to = None;
        self.editing_message = None;
        if self.bot_keyboard.force_reply && !self.bot_keyboard.has_markup() {
            self.bot_keyboard.placeholder = None;
            self.bot_keyboard.force_reply = false;
        }
    }

    /// Calculate effective line count considering explicit newlines and line length wrapping
    pub fn calculate_line_count(&self) -> usize {
        let text = self.ime_machine.text();
        if text.is_empty() {
            return 1;
        }
        let explicit_lines = text.split('\n').count();
        let mut total_lines = 0;
        for line in text.split('\n') {
            let char_count = line.chars().count();
            let wrapped = char_count / 48;
            total_lines += 1 + wrapped;
        }
        total_lines.max(explicit_lines).max(1)
    }

    /// Dynamically compute composer container height clamped to [44.0, 192.0]
    pub fn calculate_content_height(&self) -> Pixels {
        let lines = self.calculate_line_count();
        let computed = MIN_COMPOSER_HEIGHT + (lines.saturating_sub(1) as f32) * LINE_HEIGHT;
        px(computed.clamp(MIN_COMPOSER_HEIGHT, MAX_COMPOSER_HEIGHT))
    }

    /// Whether the text buffer exceeds maximum view bounds and requires internal scrolling
    pub fn is_overflow_scroll_active(&self) -> bool {
        self.calculate_line_count() > 8
    }

    /// Width- and CJK-aware visual line count estimator used by the OpenBot composer to decide
    /// when a single paragraph wraps across multiple lines (compact pill -> expanded card) and
    /// when the text surface exceeds OpenBot's max-height (`136px`) and scrolls vertically.
    pub fn estimate_wrapped_visual_lines(&self) -> usize {
        let text = self.ime_machine.text();
        let preedit_len = self.ime_machine.preedit_text().map_or(0, str::len);
        if text.is_empty() && preedit_len == 0 {
            return 1;
        }
        let font_px = self.palette.scaled_px(self.palette.font_size_px as f32).max(12.0);
        let measured_w = self.measured_editor_width.get();
        let max_line_w = if measured_w > 40.0 {
            measured_w
        } else {
            360.0
        };
        let mut total_lines = 0usize;
        for paragraph in text.split('\n') {
            if paragraph.is_empty() {
                total_lines += 1;
                continue;
            }
            let mut lines_in_para = 1usize;
            let mut cur_w = 0.0f32;
            for ch in paragraph.chars() {
                let char_w = if ch.is_ascii() {
                    font_px * 0.56
                } else {
                    font_px * 1.02
                };
                if cur_w > 0.0 && cur_w + char_w > max_line_w {
                    lines_in_para += 1;
                    cur_w = char_w;
                } else {
                    cur_w += char_w;
                }
            }
            total_lines += lines_in_para;
        }
        let line_h = (font_px * 1.46).round().max(22.0);
        let measured_h = self.measured_editor_height.get();
        let from_measured = if measured_h > 1.0 {
            (measured_h / line_h).ceil().max(1.0) as usize
        } else {
            1
        };
        total_lines.max(from_measured).max(1)
    }

    /// Returns `true` when the OpenBot composer editor content exceeds the `136px` vertical scroll cap.
    pub fn is_openbot_editor_scrollable(&self) -> bool {
        let font_px = self.palette.scaled_px(self.palette.font_size_px as f32).max(12.0);
        let line_h = (font_px * 1.46).round().max(22.0);
        let est_h = (self.estimate_wrapped_visual_lines() as f32) * line_h;
        est_h > OPENBOT_COMPOSER_EDITOR_MAX_HEIGHT_PX
            || self.measured_editor_height.get() > OPENBOT_COMPOSER_EDITOR_MAX_HEIGHT_PX
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// Returns `true` when `text` invokes an isolated side-workflow slash command
    /// (`/btw` one-shot side question or `/goal` autonomous judge control) that may
    /// dispatch without being deferred into the sequential follow-up prompt queue.
    pub fn is_side_workflow_command(text: &str) -> bool {
        let trimmed = text.trim_start();
        trimmed == "/btw"
            || trimmed.starts_with("/btw ")
            || trimmed == "/goal"
            || trimmed.starts_with("/goal ")
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.ime_machine = ImeSafetyMachine::with_text(text);
        self.editor.selection_anchor = None;
        self.text_selection_dragging_flag.set(false);
        self.text_drag_mode = ComposerTextDragMode::None;
        if self.ime_machine.text().is_empty() {
            *self.painted_text_layout.borrow_mut() = None;
            self.wrapped_expanded_sticky = false;
            self.measured_editor_height.set(0.0);
            self.editor_scroll_handle.set_offset(Point::default());
        }
        self.prompt_mode = detect_prompt_mode(self.ime_machine.text());
        if self.prompt_queue.is_editing() {
            self.prompt_queue
                .update_inline_edit_text(self.ime_machine.text().to_string());
        }
        let now = Self::now_ms();
        self.record_draft_journal_edit(now);
        self.sync_bot_menu_compact_state(None);
    }

    pub fn text(&self) -> &str {
        self.ime_machine.text()
    }

    pub fn clear(&mut self) {
        self.ime_machine.clear();
        self.editor.selection_anchor = None;
        self.text_selection_dragging_flag.set(false);
        self.text_drag_mode = ComposerTextDragMode::None;
        *self.painted_text_layout.borrow_mut() = None;
        self.wrapped_expanded_sticky = false;
        self.measured_editor_height.set(0.0);
        self.editor_scroll_handle.set_offset(Point::default());
        self.last_caret_scroll_sig = (0, 0, 0);
        self.prompt_mode = PromptMode::Chat;
        self.bot_ac_visible = false;
        self.bot_ac_matches.clear();
        self.bot_ac_selected = 0;
        self.bot_ac_pinned_by_button = false;
        self.hermes_ac_visible = false;
        self.hermes_ac_matches.clear();
        self.hermes_ac_selected = 0;
        self.hermes_ac_pinned_by_button = false;
        self.autocomplete.hide();
        self.sync_bot_menu_compact_state(None);
    }

    /// Starts a single-click caret placement / drag selection, double-click word selection,
    /// or triple-click line selection inside the composer text area.
    pub fn begin_text_selection(&mut self, byte_idx: usize, click_count: usize, shift: bool) {
        self.is_input_focused = true;
        self.editor.selector_search_focused = false;
        if self.ime_machine.is_composing() {
            self.ime_machine.on_ime_cancel();
        }
        if self.ime_machine.text().is_empty() {
            self.editor.selection_anchor = None;
            self.ime_machine.cursor_index = 0;
            self.text_selection_dragging_flag.set(false);
            self.text_drag_mode = ComposerTextDragMode::None;
            crate::components::ui::notify_caret_activity();
            self.sync_autocomplete();
            return;
        }
        if click_count >= 3 {
            let range = self.editor.select_line_at(&mut self.ime_machine, byte_idx);
            self.text_drag_mode = ComposerTextDragMode::Line(range);
            self.text_selection_dragging_flag.set(true);
        } else if click_count == 2 {
            let range = self.editor.select_word_at(&mut self.ime_machine, byte_idx);
            self.text_drag_mode = ComposerTextDragMode::Word(range);
            self.text_selection_dragging_flag.set(true);
        } else {
            self.editor
                .set_cursor_byte(&mut self.ime_machine, byte_idx, shift);
            self.text_drag_mode = ComposerTextDragMode::Char;
            self.text_selection_dragging_flag.set(true);
        }
        crate::components::ui::notify_caret_activity();
        self.sync_autocomplete();
    }

    /// Updates an in-progress mouse drag selection to `byte_idx`, returning `true` if changed.
    pub fn update_text_selection_drag(&mut self, byte_idx: usize) -> bool {
        let prev = (self.editor.selection_anchor, self.ime_machine.cursor_index);
        match self.text_drag_mode.clone() {
            ComposerTextDragMode::None => {
                self.text_selection_dragging_flag.set(false);
                return false;
            }
            ComposerTextDragMode::Char => {
                self.editor
                    .set_cursor_byte(&mut self.ime_machine, byte_idx, true);
            }
            ComposerTextDragMode::Word(anchor_range) => {
                let cur_word = crate::views::stage::selectable_text::word_range_at(
                    self.ime_machine.text(),
                    byte_idx,
                );
                if cur_word.start < anchor_range.start {
                    self.editor.set_selection_range(
                        &mut self.ime_machine,
                        anchor_range.end,
                        cur_word.start,
                    );
                } else {
                    self.editor.set_selection_range(
                        &mut self.ime_machine,
                        anchor_range.start,
                        cur_word.end.max(anchor_range.end),
                    );
                }
            }
            ComposerTextDragMode::Line(anchor_range) => {
                let cur_line = crate::views::composer::editor_state::line_range_at(
                    self.ime_machine.text(),
                    byte_idx,
                );
                if cur_line.start < anchor_range.start {
                    self.editor.set_selection_range(
                        &mut self.ime_machine,
                        anchor_range.end,
                        cur_line.start,
                    );
                } else {
                    self.editor.set_selection_range(
                        &mut self.ime_machine,
                        anchor_range.start,
                        cur_line.end.max(anchor_range.end),
                    );
                }
            }
        }
        let changed = (self.editor.selection_anchor, self.ime_machine.cursor_index) != prev;
        if changed {
            crate::components::ui::notify_caret_activity();
            self.sync_autocomplete();
        }
        changed
    }

    /// Finishes an active mouse drag selection cleanly.
    pub fn finish_text_selection_drag(&mut self) {
        self.text_selection_dragging_flag.set(false);
        self.text_drag_mode = ComposerTextDragMode::None;
        if self.editor.selection_anchor == Some(self.ime_machine.cursor_index) {
            self.editor.selection_anchor = None;
        }
    }

    pub(crate) fn handle_text_selection_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.text_selection_dragging_flag.get() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.finish_text_selection_drag();
            cx.notify();
            return;
        }
        let byte_opt = self
            .painted_text_layout
            .borrow()
            .as_ref()
            .filter(|p| p.raw_text_len > 0)
            .map(|p| p.raw_byte_for_position(event.position, false));
        if let Some(byte_idx) = byte_opt {
            if self.update_text_selection_drag(byte_idx) {
                cx.notify();
            }
        }
    }

    // -----------------------------------------------------------------------
    // OC-M6 (`OC-F33`): AgentMode Tab/Shift+Tab Cycling (`Build`/`Plan`/`Explore`)
    // -----------------------------------------------------------------------

    #[inline]
    pub const fn agent_mode(&self) -> AgentMode {
        self.agent_mode
    }

    pub fn set_agent_mode(&mut self, mode: AgentMode) {
        self.agent_mode = mode;
    }

    /// Cycles Fabushi primary agent modes (`Build` -> `Plan` -> `Explore` -> `Build`,
    /// or reversed on `Shift+Tab` / `backtab`) and queues an outbound mode change hook.
    pub fn cycle_agent_mode(&mut self, reverse: bool) -> AgentMode {
        let next = if reverse {
            match self.agent_mode {
                AgentMode::Build => AgentMode::Explore,
                AgentMode::Plan => AgentMode::Build,
                AgentMode::Explore => AgentMode::Plan,
            }
        } else {
            match self.agent_mode {
                AgentMode::Build => AgentMode::Plan,
                AgentMode::Plan => AgentMode::Explore,
                AgentMode::Explore => AgentMode::Build,
            }
        };
        self.agent_mode = next;
        self.pending_agent_mode_change = Some(next);
        next
    }

    pub fn next_agent_mode(&mut self) -> AgentMode {
        self.cycle_agent_mode(false)
    }

    pub fn prev_agent_mode(&mut self) -> AgentMode {
        self.cycle_agent_mode(true)
    }

    pub fn take_agent_mode_change(&mut self) -> Option<AgentMode> {
        self.pending_agent_mode_change.take()
    }

    // -----------------------------------------------------------------------
    // OC-M6 (`OC-F33`): Prompt Queue / Steer Strip (`QueueMachine`)
    // -----------------------------------------------------------------------

    pub fn enqueue_or_steer_prompt(
        &mut self,
        text: impl Into<String>,
        delivery: Delivery,
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        let agent = Some(self.agent_mode.as_str().to_string());
        let model = (!self.active_model_label.trim().is_empty())
            .then(|| self.active_model_label.clone());
        self.prompt_queue
            .enqueue_prompt(text, delivery, agent, model, now_ms)
    }

    pub fn set_queue_session_reverted(&mut self, reverted: bool) {
        self.prompt_queue.set_reverted(reverted);
    }

    pub fn take_queue_mutations(&mut self) -> Vec<DispatchedQueueMutation> {
        self.prompt_queue.drain_mutations()
    }

    pub fn on_queue_mutation_succeeded(&mut self, attempt: Attempt) {
        let _ = self.prompt_queue.on_mutation_succeeded(attempt);
        self.apply_queue_editor_side_effects();
    }

    pub fn on_queue_mutation_failed(
        &mut self,
        attempt: Attempt,
        network_ambiguous: bool,
        now_ms: u64,
        error: impl Into<String>,
    ) {
        let _ = self
            .prompt_queue
            .on_mutation_failed(attempt, network_ambiguous, now_ms, error);
        self.apply_queue_editor_side_effects();
    }

    pub fn on_queue_synced(
        &mut self,
        server_ids: Vec<String>,
        delivered_ids: Vec<String>,
        now_ms: u64,
    ) {
        let _ = self
            .prompt_queue
            .on_synced(server_ids, delivered_ids, now_ms);
        self.apply_queue_editor_side_effects();
    }

    pub fn tick_prompt_queue(&mut self, now_ms: u64) {
        let _ = self.prompt_queue.tick(now_ms);
        self.apply_queue_editor_side_effects();
    }

    pub fn take_queue_unrevert_request(&mut self) -> bool {
        self.prompt_queue.take_unrevert_request()
    }

    pub fn handle_queue_bar_action(&mut self, action: QueueBarAction, now_ms: u64) {
        let draft_stash = if !self.prompt_queue.is_editing() && !self.text().is_empty() {
            Some(self.text().to_string())
        } else {
            None
        };
        let _ = self.prompt_queue.handle_action(action, draft_stash, now_ms);
        self.apply_queue_editor_side_effects();
    }

    fn apply_queue_editor_side_effects(&mut self) {
        if let Some(edit_text) = self.prompt_queue.take_editor_load() {
            self.ime_machine = ImeSafetyMachine::with_text(edit_text);
            self.prompt_mode = detect_prompt_mode(self.ime_machine.text());
            self.is_input_focused = true;
            self.sync_bot_menu_compact_state(None);
        } else if let Some(restored) = self.prompt_queue.take_draft_restore() {
            self.ime_machine = ImeSafetyMachine::with_text(restored);
            self.prompt_mode = detect_prompt_mode(self.ime_machine.text());
            self.sync_bot_menu_compact_state(None);
        }
    }

    // -----------------------------------------------------------------------
    // OC-M6 (`OC-F33`): Workspace `@` Fuzzy & Dynamic `/` Commands
    // -----------------------------------------------------------------------

    /// Binds the active workspace root, indexing `@` fuzzy files/dirs/agents/skills
    /// and discovering `.fabushi/commands/*.md` & `.opencode/commands/*.md` into the
    /// single unified slash command list.
    pub fn set_workspace_root(&mut self, root: impl Into<PathBuf>) -> (usize, usize) {
        let root_path = root.into();
        self.workspace_root = Some(root_path.clone());
        let counts = self.autocomplete.set_workspace_root(root_path);
        self.sync_hermes_commands_from_registry();
        counts
    }

    pub fn set_workspace_agents(&mut self, agents: Vec<WorkspaceMention>) {
        self.autocomplete.set_workspace_agents(agents);
    }

    pub fn set_workspace_skills(&mut self, skills: Vec<WorkspaceMention>) {
        self.autocomplete.set_workspace_skills(skills);
    }

    pub fn set_workspace_sessions(&mut self, sessions: Vec<WorkspaceMention>) {
        self.autocomplete.set_workspace_sessions(sessions);
    }

    pub fn register_mcp_prompts(&mut self, prompts: Vec<McpPromptSpec>) {
        self.autocomplete.register_mcp_prompts(prompts);
        self.sync_hermes_commands_from_registry();
    }

    /// Synchronizes `hermes_commands` from the single unified `DynamicSlashRegistry`.
    pub fn sync_hermes_commands_from_registry(&mut self) {
        let unified = self.autocomplete.dynamic_slash_registry.all_commands();
        self.hermes_commands = slash_options_from_dynamic_commands(&unified);
        self.sync_autocomplete();
    }

    // -----------------------------------------------------------------------
    // OC-M6 (`OC-F33`): `!cmd` Direct Shell Mode
    // -----------------------------------------------------------------------

    #[inline]
    pub const fn is_shell_mode(&self) -> bool {
        matches!(self.prompt_mode, PromptMode::DirectShell)
    }

    pub fn sync_prompt_mode(&mut self) -> PromptMode {
        self.prompt_mode = detect_prompt_mode(self.text());
        self.prompt_mode
    }

    /// Dispatches a `!cmd` direct shell request when the input starts with `!`.
    pub fn submit_direct_shell_if_active(&mut self, now_ms: u64) -> bool {
        if let Some(parsed) = parse_direct_shell_input(self.text()) {
            self.pending_direct_shell = Some(DirectShellRequest {
                command: parsed.command,
                working_dir: self.workspace_root.clone(),
                timeout_ms: DEFAULT_DIRECT_SHELL_TIMEOUT_MS,
            });
            self.clear_active_draft_tombstone(now_ms);
            self.clear();
            true
        } else {
            false
        }
    }

    pub fn take_direct_shell_request(&mut self) -> Option<DirectShellRequest> {
        self.pending_direct_shell.take()
    }

    pub fn set_last_shell_outcome(&mut self, outcome: Option<ShellExecOutcome>) {
        self.last_shell_outcome = outcome;
    }

    // -----------------------------------------------------------------------
    // OC-M6 (`OC-F33`): Crash-Safe `opencode_core::DraftJournal` Persistence
    // -----------------------------------------------------------------------

    /// Opens or creates a crash-safe [`DraftJournal`] at `path` (owner-only `0600`),
    /// returning any recovered draft for the active chat key.
    pub fn attach_draft_journal(
        &mut self,
        path: impl Into<PathBuf>,
    ) -> Result<Option<String>, DraftJournalError> {
        let journal = DraftJournal::open(path)?;
        let recovered = journal
            .get(&self.active_draft_chat_key)
            .map(|e| e.text.clone())
            .filter(|s| !s.is_empty());
        self.draft_journal = Some(journal);
        if let Some(ref draft) = recovered {
            if self.text().is_empty() {
                self.ime_machine = ImeSafetyMachine::with_text(draft.clone());
                self.prompt_mode = detect_prompt_mode(self.ime_machine.text());
            }
        }
        Ok(recovered)
    }

    /// Switches the active chat key tracked by the [`DraftJournal`] and returns
    /// any previously persisted draft for that chat.
    pub fn set_draft_chat_key(&mut self, chat_key: impl Into<String>) -> Option<String> {
        self.active_draft_chat_key = chat_key.into();
        self.draft_journal
            .as_ref()
            .and_then(|j| j.get(&self.active_draft_chat_key))
            .map(|e| e.text.clone())
            .filter(|s| !s.is_empty())
    }

    /// Records the current composer buffer into the write-behind [`DraftJournal`].
    pub fn record_draft_journal_edit(&mut self, now_ms: u64) {
        if let Some(ref mut journal) = self.draft_journal {
            let text = self.ime_machine.text().to_string();
            let unchanged = journal
                .get(&self.active_draft_chat_key)
                .is_some_and(|e| e.text == text);
            if !unchanged {
                journal.record_edit(self.active_draft_chat_key.clone(), text, now_ms);
            }
            let _ = journal.tick_flush(now_ms);
        }
    }

    /// Records an empty tombstone in [`DraftJournal`] after a message/command is submitted
    /// so crash recovery never resurrects an already-sent draft.
    pub fn clear_active_draft_tombstone(&mut self, now_ms: u64) {
        if let Some(ref mut journal) = self.draft_journal {
            journal.clear_draft(self.active_draft_chat_key.clone(), now_ms);
            let _ = journal.tick_flush(now_ms);
        }
    }

    /// Advances write-behind coalescing (250ms window) for the [`DraftJournal`].
    pub fn tick_draft_journal(&mut self, now_ms: u64) -> Result<bool, DraftJournalError> {
        match self.draft_journal.as_mut() {
            Some(journal) => journal.tick_flush(now_ms),
            None => Ok(false),
        }
    }

    /// Synchronously flushes dirty drafts to disk (`.tmp -> sync_all -> rename -> 0600`)
    /// on Hide / Close / Quit / SessionEnd / Explicit lifecycle transitions.
    pub fn flush_draft_journal(&mut self, reason: FlushReason) -> Result<bool, DraftJournalError> {
        match self.draft_journal.as_mut() {
            Some(journal) => journal.flush_now(reason),
            None => Ok(false),
        }
    }

    fn has_any_autocomplete_popup_open(&self) -> bool {
        self.inline_bot_query_active.is_some()
            || (self.dollar_ac_visible && !self.dollar_ac_matches.is_empty())
            || (self.bot_ac_visible && !self.bot_ac_matches.is_empty())
            || (self.hermes_slash_enabled
                && self.bot_slash_commands.is_empty()
                && self.hermes_ac_visible
                && !self.hermes_ac_matches.is_empty())
            || (self.autocomplete.is_open && self.autocomplete.row_count() > 0)
    }

    fn handle_composer_key_down_oc_m6(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform || ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let now_ms = Self::now_ms();

        if self.is_input_focused
            && !(self.editor.selector_search_focused && self.is_emoji_picker_open)
            && !self.ime_machine.is_composing()
        {
            let ac_open = self.has_any_autocomplete_popup_open();

            // 1. Tab / Shift+Tab (backtab) cycles Build / Plan / Explore when no popup is open.
            if !ac_open && !self.is_compose_isolated && !cmd && !alt {
                if ks.key == "backtab" || (ks.key == "tab" && shift) {
                    self.prev_agent_mode();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if ks.key == "tab" && !shift {
                    self.next_agent_mode();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
            }

            // 2. Inline editing of a queued prompt: Enter saves, Escape cancels & restores draft.
            if self.prompt_queue.is_editing() && !ac_open {
                if ks.key == "enter" && !shift {
                    self.handle_queue_bar_action(QueueBarAction::SaveEdit, now_ms);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if ks.key == "escape" {
                    self.handle_queue_bar_action(QueueBarAction::CancelEdit, now_ms);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
            }

            // 3. `!cmd` direct shell mode submit / exit.
            if !ac_open && self.sync_prompt_mode() == PromptMode::DirectShell {
                if ks.key == "enter" && !shift && !cmd && !alt {
                    if self.submit_direct_shell_if_active(now_ms) {
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                } else if ks.key == "escape" {
                    self.clear();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
            }

            // 4. Busy agent submit -> Queue (Enter), QueueFirst (Alt+Enter), Steer (Mod+Enter).
            if self.is_agent_busy
                && !ac_open
                && ks.key == "enter"
                && !shift
                && !self.text().trim().is_empty()
                && !Self::is_side_workflow_command(self.text())
                && self.editing_message.is_none()
            {
                let delivery = PromptQueueBar::delivery_for_submit_modifiers(alt, cmd);
                let text = self.text().to_string();
                let effects = self.enqueue_or_steer_prompt(text, delivery, now_ms);
                let blocked = effects
                    .iter()
                    .any(|e| matches!(e, QueueEffect::BlockedByRevert { .. }));
                if !blocked {
                    self.clear_active_draft_tombstone(now_ms);
                    self.clear();
                }
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }

        let prev_submitted = self.submitted_message.is_some();
        self.handle_key_down(event, cx);
        self.prompt_mode = detect_prompt_mode(self.text());
        if self.prompt_queue.is_editing() {
            self.prompt_queue
                .update_inline_edit_text(self.text().to_string());
        }
        if !prev_submitted && self.submitted_message.is_some() {
            self.clear_active_draft_tombstone(now_ms);
        } else {
            self.record_draft_journal_edit(now_ms);
        }
    }

    fn render_workspace_mention_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.autocomplete.is_open
            || self.autocomplete.autocomplete_type != AutocompleteType::Mentions
            || !self.autocomplete.mention_rows.is_empty()
            || !self.autocomplete.workspace_mentions_enabled
            || self.autocomplete.workspace_mention_rows.is_empty()
        {
            return None;
        }
        let is_zh = self.lang_id.starts_with("zh");
        let pal = self.palette;
        let is_apple = pal.is_apple_style();
        let ob = pal.openbot_palette();
        let rows = self.autocomplete.workspace_mention_rows.clone();
        let total = rows.len();
        let sel = (self.autocomplete.selected_index.max(0) as usize).min(total.saturating_sub(1));
        let window_start = if total > 7 && sel >= 4 {
            (sel - 3).min(total - 7)
        } else {
            0
        };
        let visible: Vec<_> = rows
            .into_iter()
            .enumerate()
            .skip(window_start)
            .take(7)
            .collect();
        let bg: Rgba = if is_apple {
            ob.bg_surface_raised()
        } else {
            rgb(pal.menu_bg).into()
        };
        let border: Rgba = if is_apple {
            ob.border_hairline()
        } else {
            rgb(pal.border_fg).into()
        };
        let row_sel: Rgba = if is_apple {
            ob.bg_control_active()
        } else {
            rgb(pal.input_bg).into()
        };
        let row_hover: Rgba = if is_apple {
            ob.hover()
        } else {
            rgb(pal.menu_hover_bg).into()
        };

        Some(
            div()
                .id("fabushi-workspace-mention-popup")
                .mb(px(6.0))
                .w_full()
                .max_h(px(240.0))
                .overflow_y_scroll()
                .rounded(px(12.0))
                .bg(bg)
                .border_1()
                .border_color(border)
                .p(px(5.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.accent))
                                .child(if is_zh {
                                    format!("Fabushi 工作区引用 ({}/{total})", sel + 1)
                                } else {
                                    format!("Fabushi Workspace (@) ({}/{total})", sel + 1)
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(pal.text_secondary))
                                .child("File · Dir · Agent · Skill · Session"),
                        ),
                )
                .children(visible.into_iter().map(|(idx, m)| {
                    let is_sel = idx == sel;
                    let badge_col = m.item.kind.badge_color();
                    let badge_lbl = m.item.kind.badge_label(is_zh);
                    let token_insert = format!("{} ", m.item.insert_token);
                    div()
                        .id(SharedString::from(format!("ws-mention-row-{idx}")))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .when(is_sel, |d| d.bg(row_sel))
                        .hover(move |s| s.bg(row_hover))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.replace_active_trigger_token(&token_insert);
                                this.autocomplete.hide();
                                cx.notify();
                            }),
                        )
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.5))
                                        .py(px(1.5))
                                        .rounded(px(5.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(badge_col, 0.16))
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(badge_col))
                                        .child(badge_lbl),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(rgb(pal.text_primary))
                                        .child(m.item.label),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .text_color(rgb(pal.text_secondary))
                                .child(m.item.detail),
                        )
                }))
                .into_any_element(),
        )
    }

    fn render_shell_mode_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.prompt_mode != PromptMode::DirectShell && self.last_shell_outcome.is_none() {
            return None;
        }
        let is_zh = self.lang_id.starts_with("zh");
        let outcome_pill = self.last_shell_outcome.as_ref().map(|outcome| {
            let (badge_col, label) = match outcome {
                ShellExecOutcome::Exited { exit_code: 0, .. } => {
                    (0x27AE60u32, outcome.status_badge(is_zh))
                }
                ShellExecOutcome::Exited { exit_code: _, .. } => {
                    (0xE74C3Cu32, outcome.status_badge(is_zh))
                }
                ShellExecOutcome::TimedOut { .. } => (0xE67E22u32, outcome.status_badge(is_zh)),
                ShellExecOutcome::Killed { .. } => (0xE74C3Cu32, outcome.status_badge(is_zh)),
            };
            div()
                .px(px(6.0))
                .py(px(1.5))
                .rounded(px(5.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(badge_col, 0.16))
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(badge_col))
                .child(label)
        });

        Some(
            div()
                .id("fabushi-direct-shell-mode-banner")
                .mb(px(5.0))
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(9.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(0xE67E22, 0.12))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(0xE67E22, 0.42))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(rgb(0xE67E22))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child("!cmd"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xE67E22))
                                .child(if self.prompt_mode == PromptMode::DirectShell {
                                    if is_zh {
                                        "Fabushi Shell 直连模式 · Enter 执行 · Esc 退出"
                                    } else {
                                        "Fabushi Direct Shell Mode · Enter to run · Esc to exit"
                                    }
                                } else if is_zh {
                                    "上次 Shell 执行结果"
                                } else {
                                    "Last direct shell result"
                                }),
                        )
                        .when_some(outcome_pill, |row, pill| row.child(pill)),
                )
                .child(
                    div()
                        .id("fabushi-shell-mode-dismiss")
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(rgb(0xE67E22))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.last_shell_outcome = None;
                                if this.prompt_mode == PromptMode::DirectShell {
                                    this.clear();
                                }
                                cx.notify();
                            }),
                        )
                        .child("✕"),
                )
                .into_any_element(),
        )
    }

    pub fn apply_theme(&mut self, palette: TdesktopThemePalette, lang_id: impl Into<String>) {
        self.palette = palette;
        self.lang_id = lang_id.into();
    }

    pub fn handle_enter(&mut self, is_shift: bool) -> KeyAction {
        let insert_newline = if self.send_on_enter {
            is_shift
        } else {
            !is_shift
        };
        let action = self.ime_machine.handle_enter_key(insert_newline);
        if action == KeyAction::None && !insert_newline && !self.editor.attachments.is_empty() {
            return KeyAction::SendMessage;
        }
        action
    }

    pub fn toggle_attachments(&mut self) {
        self.attachments_drawer.toggle();
        if self.attachments_drawer.is_open {
            self.is_emoji_picker_open = false;
            self.editor.send_options_open = false;
        }
    }

    pub fn toggle_formatting(&mut self) {
        self.is_formatting_open = !self.is_formatting_open;
        self.formatting_bar.is_visible = self.is_formatting_open;
    }

    pub fn toggle_emoji_picker(&mut self) {
        self.is_emoji_picker_open = !self.is_emoji_picker_open;
        if self.is_emoji_picker_open {
            self.attachments_drawer.close();
            self.editor.send_options_open = false;
        }
    }

    pub fn start_voice_recording(&mut self, x: f32, y: f32) {
        self.voice_gesture.on_press_start(x, y);
    }

    pub fn move_voice_recording(&mut self, x: f32, y: f32) {
        self.voice_gesture.on_pointer_move(x, y);
    }

    pub fn end_voice_recording(&mut self) {
        self.voice_press_started_at = None;
        self.voice_gesture.on_press_end();
    }

    pub fn send_voice_recording(&mut self) {
        self.voice_press_started_at = None;
        self.voice_gesture.stop_and_send();
    }

    pub fn lock_voice_recording(&mut self) {
        self.voice_gesture.lock();
    }

    pub fn cancel_voice_recording(&mut self) {
        self.voice_press_started_at = None;
        self.voice_gesture.cancel();
    }

    pub fn is_recording_voice(&self) -> bool {
        self.voice_gesture.is_recording()
    }
}

impl Default for CanonicalComposer {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for CanonicalComposer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_handle.is_none() {
            self.focus_handle = Some(cx.focus_handle());
        }
        let focus = self.focus_handle.clone().unwrap();

        let text = self.ime_machine.text().to_string();
        self.prompt_mode = detect_prompt_mode(&text);
        let cursor = self.ime_machine.cursor_index;
        let selection = self.editor.clamped_selected_range(&text, cursor);
        let preedit = self.ime_machine.preedit_text().map(str::to_string);
        let is_recording = self.voice_gesture.is_recording();

        let context_badges = extract_context_reference_badges(&text);
        let ac_popup = self
            .render_autocomplete_overlay(&text, cursor, cx)
            .or_else(|| self.render_workspace_mention_popup(cx));
        let queue_bar = (!self.is_compose_isolated)
            .then(|| {
                self.prompt_queue
                    .render(&self.palette, &self.lang_id, cx, |this, act, cx| {
                        this.handle_queue_bar_action(act, Self::now_ms());
                        cx.notify();
                    })
            })
            .flatten();
        let shell_mode_banner = (!self.is_compose_isolated)
            .then(|| self.render_shell_mode_banner(cx))
            .flatten();
        let context_ref_strip = self.render_context_ref_strip(context_badges, cx);
        let banner = render_composer_context_banner(
            self.replying_to.as_ref(),
            self.editing_message.as_ref(),
            &self.editor.attachments,
            &self.palette,
            &self.lang_id,
            cx,
            |this, act, cx| this.handle_bar_action(act, cx),
        );

        let tab_idx = match self.selector_tab {
            SelectorTabKind::Emoji => 0,
            SelectorTabKind::Stickers => 1,
            SelectorTabKind::Gifs => 2,
        };

        let is_apple = self.palette.is_apple_style();
        let ob = self.palette.openbot_palette();
        let preedit_len = preedit.as_deref().map_or(0, str::len);
        let has_text_or_preedit = !text.is_empty() || preedit_len > 0;
        if !has_text_or_preedit {
            *self.painted_text_layout.borrow_mut() = None;
            if self.text_selection_dragging_flag.get() {
                self.finish_text_selection_drag();
            }
        }
        if !has_text_or_preedit && self.editor.attachments.is_empty() {
            self.wrapped_expanded_sticky = false;
            self.measured_editor_height.set(0.0);
        } else if text.contains('\n')
            || self.estimate_wrapped_visual_lines() >= 2
            || self.measured_editor_height.get() >= OPENBOT_COMPOSER_WRAP_THRESHOLD_PX
            || !self.editor.attachments.is_empty()
        {
            self.wrapped_expanded_sticky = true;
        }
        let scroll_sig = (text.len(), cursor, preedit_len);
        let caret_changed = scroll_sig != self.last_caret_scroll_sig;
        self.last_caret_scroll_sig = scroll_sig;
        let scroll_caret_into_view = if caret_changed && self.is_input_focused {
            if cursor >= text.len() {
                self.editor_scroll_handle.scroll_to_bottom();
                false
            } else {
                true
            }
        } else {
            false
        };
        let editor_scroll_props = ComposerEditorScrollProps {
            scroll_handle: self.editor_scroll_handle.clone(),
            measured_width: self.measured_editor_width.clone(),
            measured_height: self.measured_editor_height.clone(),
            painted_text_layout: self.painted_text_layout.clone(),
            sticky_expanded: self.wrapped_expanded_sticky,
            scroll_caret_into_view,
        };
        let drag_weak_move = cx.weak_entity();
        let drag_weak_up = cx.weak_entity();
        let selection_drag_observer = TextSelectionDragObserver::new(
            self.text_selection_dragging_flag.clone(),
            Rc::new(move |ev: &MouseMoveEvent, _window, app| {
                let _ = drag_weak_move.update(app, |this, view_cx| {
                    this.handle_text_selection_mouse_move(ev, view_cx);
                });
            }),
            Rc::new(move |_ev: &MouseUpEvent, _window, app| {
                let _ = drag_weak_up.update(app, |this, view_cx| {
                    this.finish_text_selection_drag();
                    view_cx.notify();
                });
            }),
        );
        let cmp_strip_layout = crate::views::composer::composer_ui::compute_openbot_composer_strip_layout(
            &text,
            f32::from(self.calculate_content_height()),
            self.editor.attachments.len(),
            self.is_agent_busy,
            self.compose_send_disabled,
            is_recording,
            self.is_input_focused,
            &self.palette,
        );
        let wrap_center = |child: AnyElement, align_end: bool| -> AnyElement {
            if is_apple {
                div()
                    .w_full()
                    .px(px(16.0))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(760.0))
                            .when(align_end, |el| el.flex().justify_end())
                            .child(child),
                    )
                    .into_any_element()
            } else {
                div()
                    .px(px(16.0))
                    .when(align_end, |el| el.flex().justify_end())
                    .child(child)
                    .into_any_element()
            }
        };

        div()
            .id("canonical-composer-root")
            .track_focus(&focus)
            .key_context("CanonicalComposer")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.handle_composer_key_down_oc_m6(ev, cx);
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.voice_gesture.is_recording() && !this.voice_gesture.is_locked() {
                    this.handle_bar_action(ComposerBarAction::MoveVoice(ev.position), cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.voice_gesture.is_recording() && !this.voice_gesture.is_locked() {
                    this.handle_bar_action(ComposerBarAction::ReleaseVoice, cx);
                }
            }))
            .on_drop::<gpui::ExternalPaths>(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                let files = paths.paths().to_vec();
                if !files.is_empty() {
                    this.stage_attachments(files);
                    cx.notify();
                }
            }))
            .relative()
            .w_full()
            .flex_shrink_0()
            .bg(if is_apple { ob.bg_canvas() } else { rgb(self.palette.composer_bg).into() })
            .flex()
            .flex_col()
            .child(selection_drag_observer)
            .when_some(ac_popup, |el, pop| el.child(wrap_center(pop, false)))
            .when_some(queue_bar, |el, bar| el.child(wrap_center(bar, false)))
            .when_some(shell_mode_banner, |el, b| el.child(wrap_center(b, false)))
            .when(self.attachments_drawer.is_open, |el| {
                el.child(wrap_center(
                    render_attachments_drawer_with_apps(
                        &self.attach_mini_apps,
                        self.current_peer_type_mask,
                        &self.palette,
                        &self.lang_id,
                        cx,
                        |this, act, cx| this.handle_popup_action(act, cx),
                    ),
                    false,
                ))
            })
            .when(self.is_emoji_picker_open, |el| {
                el.child(wrap_center(
                    render_tabbed_selector_popup(
                        tab_idx,
                        &self.tabbed_selector.search_query,
                        self.editor.selector_search_focused,
                        &self.emoji_list,
                        &self.stickers_list,
                        &self.gifs_list,
                        &self.palette,
                        &self.lang_id,
                        cx,
                        |this, act, cx| this.handle_selector_action(act, cx),
                    ),
                    true,
                ))
            })
            .when(self.editor.send_options_open, |el| {
                el.child(wrap_center(
                    render_send_options_popup(
                        &self.palette,
                        &self.lang_id,
                        cx,
                        |this, act, cx| this.handle_popup_action(act, cx),
                    ),
                    true,
                ))
            })
            .when(self.is_formatting_open, |el| {
                el.child(wrap_center(
                    render_formatting_toolbar(
                        &self.formatting_bar,
                        &self.palette,
                        cx,
                        |this, act, cx| this.handle_popup_action(act, cx),
                    ),
                    false,
                ))
            })
            .when_some(banner, |el, b| el.child(b))
            .when_some(
                cmp_strip_layout
                    .legacy_chip_strip_present
                    .then_some(context_ref_strip)
                    .flatten(),
                |el, strip| el.child(wrap_center(strip, false)),
            )
            .when_some(
                (!self.is_compose_isolated)
                    .then(|| self.active_send_as_label().map(str::to_string))
                    .flatten(),
                |el, label| {
                let bg = self.palette.input_bg;
                let border: Rgba = if is_apple {
                    ob.border_hairline()
                } else {
                    rgb(self.palette.border_fg).into()
                };
                let fg = self.palette.text_secondary;
                el.child(wrap_center(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id("cmp-send-as-pill")
                                .px(px(9.0))
                                .py(px(2.5))
                                .rounded_full()
                                .bg(rgb(bg))
                                .border_1()
                                .border_color(border)
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(rgb(fg))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.handle_bar_action(ComposerBarAction::CycleSendAs, cx);
                                }))
                                .child(format!("Send as: {label}")),
                        )
                        .into_any_element(),
                    false,
                ))
            })
            .child(if is_recording {
                render_voice_recording_strip(&self.voice_gesture, &self.palette, &self.lang_id, cx, |this, act, cx| {
                    this.handle_bar_action(act, cx);
                })
            } else {
                let should_be_small = !text.is_empty()
                    || preedit.as_deref().is_some_and(|p| !p.is_empty());
                if !self.is_compose_isolated
                    && self.bot_menu_controls.is_active
                    && self.bot_menu_controls.is_small != should_be_small
                {
                    let label = self.bot_menu_controls.text.clone();
                    self.bot_menu_controls.refresh(label, should_be_small);
                }
                let model_selector_active =
                    !self.is_compose_isolated && self.model_selector_visible;
                let composer_toolbar_layout =
                    crate::views::composer::composer_ui::compute_composer_toolbar_layout(
                        model_selector_active,
                        !cmp_strip_layout.compact || self.wrapped_expanded_sticky,
                        is_apple,
                    );
                let bot_menu_inline = composer_toolbar_layout.bot_menu_inline_in_toolbar;
                let show_web_menu = !self.is_compose_isolated && self.bot_menu_controls.is_active;
                let show_slash_btn = cmp_strip_layout.detached_slash_present
                    && !self.is_compose_isolated
                    && (!self.bot_slash_commands.is_empty() || self.hermes_slash_enabled);
                let bot_menu_view = if show_web_menu && show_slash_btn {
                    let menu_ent = self.ensure_bot_menu_entity(cx);
                    let label = self.bot_menu_controls.text.clone();
                    menu_ent.update(cx, |ctrl, _| {
                        ctrl.is_inline_toolbar = bot_menu_inline;
                        if ctrl.is_small != should_be_small {
                            ctrl.refresh(label, should_be_small);
                        }
                    });
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(menu_ent)
                            .child(self.render_bot_slash_toggle_button(cx))
                            .into_any_element(),
                    )
                } else if show_web_menu {
                    let menu_ent = self.ensure_bot_menu_entity(cx);
                    let label = self.bot_menu_controls.text.clone();
                    menu_ent.update(cx, |ctrl, _| {
                        ctrl.is_inline_toolbar = bot_menu_inline;
                        if ctrl.is_small != should_be_small {
                            ctrl.refresh(label, should_be_small);
                        }
                    });
                    Some(menu_ent.into_any_element())
                } else if show_slash_btn {
                    Some(self.render_bot_slash_toggle_button(cx))
                } else {
                    None
                };
                let side_chat_ph = self.side_chat_title_placeholder.as_deref().map(|t| {
                    if self.lang_id.starts_with("zh") {
                        format!("在 {t} 中发送消息…")
                    } else {
                        format!("Message in {t}…")
                    }
                });
                let effective_placeholder = self
                    .compose_placeholder_override
                    .as_deref()
                    .or(side_chat_ph.as_deref())
                    .or(self.bot_keyboard.placeholder.as_deref());
                let now_ms = crate::views::conversation_stage::stage_now_ms();
                let compaction_notice = self
                    .context_usage
                    .as_ref()
                    .filter(|u| {
                        !self.is_compose_isolated
                            && u.compaction_id.as_deref() != self.dismissed_compaction_id.as_deref()
                    })
                    .and_then(|u| {
                        crate::views::openbot::render_composer_compaction_notice(
                            u,
                            now_ms,
                            &self.palette,
                            &self.lang_id,
                            cx,
                            |this, cx| {
                                this.handle_bar_action(ComposerBarAction::DismissCompactionNotice, cx);
                            },
                        )
                    });
                let model_selector_info = (!self.is_compose_isolated
                    && self.model_selector_visible)
                    .then_some(ComposerModelSelectorInfo {
                        visible: true,
                        model_label: &self.active_model_label,
                        thinking_effort: &self.active_thinking_effort,
                        provider_connected: self.provider_connected,
                        picker_open: self.model_picker_open,
                    });
                let context_meter_info = (!self.is_compose_isolated)
                    .then(|| self.context_usage.as_ref())
                    .flatten()
                    .map(|usage| crate::views::composer::composer_ui::ComposerContextMeterInfo {
                        usage,
                        popover_open: self.context_popover_open,
                        now_ms,
                    });
                let input_strip = render_text_input_strip_openbot_full(
                    &text,
                    cursor,
                    selection,
                    preedit.as_deref(),
                    self.is_input_focused,
                    self.editing_message.is_some(),
                    !self.editor.attachments.is_empty(),
                    self.is_formatting_open,
                    self.is_emoji_picker_open,
                    !self.is_compose_isolated && self.bot_keyboard.has_markup(),
                    !self.is_compose_isolated && self.is_bot_keyboard_open,
                    self.is_agent_busy,
                    self.calculate_content_height(),
                    self.is_overflow_scroll_active(),
                    bot_menu_view,
                    effective_placeholder,
                    self.compose_send_disabled,
                    model_selector_info,
                    context_meter_info,
                    Some(editor_scroll_props),
                    &self.palette,
                    &self.lang_id,
                    cx,
                    |this, act, cx| this.handle_bar_action(act, cx),
                );
                let media_flags_strip = (!self.editor.attachments.is_empty()).then(|| {
                    let is_zh = self.lang_id.starts_with("zh");
                    let sp_on = self.attachment_media_spoiler;
                    let inv_on = self.attachment_invert_caption;
                    let pal = self.palette;
                    div()
                        .id("composer-media-flags-bar")
                        .w_full()
                        .px(px(12.0))
                        .pb(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("composer-toggle-media-spoiler")
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded_full()
                                .cursor_pointer()
                                .bg(if sp_on {
                                    rgb(pal.accent).into()
                                } else {
                                    TdesktopThemePalette::rgba_with_alpha(pal.border_fg, 0.35)
                                })
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if sp_on { 0xFFFFFF } else { pal.text_primary }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.attachment_media_spoiler = !this.attachment_media_spoiler;
                                    cx.notify();
                                }))
                                .child(if is_zh { "👁 剧透遮罩" } else { "👁 Hide with Spoiler" }),
                        )
                        .child(
                            div()
                                .id("composer-toggle-invert-caption")
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded_full()
                                .cursor_pointer()
                                .bg(if inv_on {
                                    rgb(pal.accent).into()
                                } else {
                                    TdesktopThemePalette::rgba_with_alpha(pal.border_fg, 0.35)
                                })
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if inv_on { 0xFFFFFF } else { pal.text_primary }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.attachment_invert_caption = !this.attachment_invert_caption;
                                    cx.notify();
                                }))
                                .child(if is_zh { "⬆️ 说明文字置顶" } else { "⬆️ Caption Above" }),
                        )
                        .into_any_element()
                });
                if compaction_notice.is_some() || media_flags_strip.is_some() {
                    let mut col = div().w_full().flex().flex_col();
                    if let Some(notice_el) = compaction_notice {
                        col = col.child(wrap_center(notice_el, false));
                    }
                    if let Some(flags_el) = media_flags_strip {
                        col = col.child(wrap_center(flags_el, false));
                    }
                    col.child(input_strip).into_any_element()
                } else {
                    input_strip
                }
            })
            .when(
                !is_recording
                    && !self.is_compose_isolated
                    && self.bot_keyboard.has_markup()
                    && self.is_bot_keyboard_open,
                |el| {
                    let kb_view = self.bot_keyboard.render_reply_keyboard(
                        &self.palette,
                        cx,
                        |this, r, c, btn, cx| {
                            this.bot_keyboard.selected_button = Some((r, c));
                            this.pending_bot_keyboard_press = Some(btn);
                            if this.bot_keyboard.single_use {
                                this.is_bot_keyboard_open = false;
                            }
                            cx.notify();
                        },
                    );
                    el.child(wrap_center(kb_view, false))
                },
            )
    }
}

#[cfg(test)]
mod oc_f33_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn canonical_composer_agent_mode_cycles_forward_and_reverse() {
        let mut comp = CanonicalComposer::new();
        assert_eq!(comp.agent_mode(), AgentMode::Build);
        assert_eq!(comp.next_agent_mode(), AgentMode::Plan);
        assert_eq!(comp.take_agent_mode_change(), Some(AgentMode::Plan));
        assert_eq!(comp.next_agent_mode(), AgentMode::Explore);
        assert_eq!(comp.next_agent_mode(), AgentMode::Build);
        assert_eq!(comp.prev_agent_mode(), AgentMode::Explore);
        assert_eq!(comp.prev_agent_mode(), AgentMode::Plan);
    }

    #[std::prelude::v1::test]
    fn canonical_composer_direct_shell_and_outcome_taxonomy() {
        let mut comp = CanonicalComposer::new();
        assert!(!comp.is_shell_mode());
        comp.set_text("!cargo check -p opencode_core");
        assert!(comp.is_shell_mode());
        assert!(comp.submit_direct_shell_if_active(10_000));
        assert!(!comp.is_shell_mode());
        let req = comp.take_direct_shell_request().expect("shell request");
        assert_eq!(req.command, "cargo check -p opencode_core");
        assert!(comp.text().is_empty());

        comp.set_last_shell_outcome(Some(ShellExecOutcome::TimedOut {
            timeout_ms: 30_000,
            partial_output: String::new(),
        }));
        assert!(matches!(
            comp.last_shell_outcome,
            Some(ShellExecOutcome::TimedOut { .. })
        ));
    }

    #[std::prelude::v1::test]
    fn canonical_composer_draft_journal_write_behind_flush_and_recovery() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let journal_path = tmp.path().join("composer_drafts.ndjson");

        {
            let mut comp = CanonicalComposer::new();
            comp.set_draft_chat_key("session:alpha");
            assert_eq!(comp.attach_draft_journal(&journal_path).expect("attach"), None);
            comp.set_text("unfinished prompt about @file:src/lib.rs");
            let flushed = comp
                .flush_draft_journal(FlushReason::Hide)
                .expect("hide flush");
            assert!(flushed);
        }

        // Crash recovery restores persisted draft cleanly
        let mut recovered_comp = CanonicalComposer::new();
        recovered_comp.set_draft_chat_key("session:alpha");
        let restored = recovered_comp
            .attach_draft_journal(&journal_path)
            .expect("recover");
        assert_eq!(
            restored.as_deref(),
            Some("unfinished prompt about @file:src/lib.rs")
        );
        assert_eq!(
            recovered_comp.text(),
            "unfinished prompt about @file:src/lib.rs"
        );
    }

    #[std::prelude::v1::test]
    fn canonical_composer_workspace_mentions_and_dynamic_slash_unified() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).expect("mkdir src");
        std::fs::write(root.join("src/engine.rs"), "pub fn run() {}").expect("write engine.rs");
        std::fs::create_dir_all(root.join(".opencode/commands")).expect("mkdir commands");
        std::fs::write(
            root.join(".opencode/commands/verify.md"),
            "---\ndescription: Run full Fabushi verification\n---\nVerify all crates.",
        )
        .expect("write verify.md");

        let mut comp = CanonicalComposer::new();
        comp.set_hermes_slash_enabled(true);
        let (files, cmds) = comp.set_workspace_root(root);
        assert!(files >= 1);
        assert_eq!(cmds, 1);
        assert!(comp.hermes_commands.iter().any(|c| c.slash_name == "/verify"));
        assert!(comp.hermes_commands.iter().any(|c| c.slash_name == "/btw"));
        assert!(comp.hermes_commands.iter().any(|c| c.slash_name == "/goal"));
        assert!(comp.hermes_commands.iter().any(|c| c.slash_name == "/billing"));

        comp.set_text("@eng");
        comp.ime_machine.cursor_index = comp.text().len();
        comp.sync_autocomplete();
        assert!(comp.autocomplete.is_open);
        assert!(comp
            .autocomplete
            .workspace_mention_rows
            .iter()
            .any(|m| m.item.label == "src/engine.rs"));
    }

    #[std::prelude::v1::test]
    fn canonical_composer_prompt_queue_inline_edit_and_revert_guard() {
        let mut comp = CanonicalComposer::new();
        comp.set_agent_busy(true);
        comp.enqueue_or_steer_prompt("follow up 1", Delivery::Queue, 1_000);
        comp.enqueue_or_steer_prompt("urgent steer", Delivery::Steer, 1_010);
        let muts = comp.take_queue_mutations();
        assert_eq!(muts.len(), 2);
        assert_eq!(comp.prompt_queue.items()[0].text, "urgent steer");

        let steer_id = comp.prompt_queue.items()[0].id.clone();
        comp.set_text("current unsent thought");
        comp.handle_queue_bar_action(QueueBarAction::BeginEdit(steer_id), 1_020);
        assert_eq!(comp.text(), "urgent steer");
        comp.set_text("edited steer");
        comp.handle_queue_bar_action(QueueBarAction::SaveEdit, 1_030);
        assert_eq!(comp.text(), "current unsent thought");
        assert_eq!(comp.prompt_queue.items()[0].text, "edited steer");

        comp.set_queue_session_reverted(true);
        let effects = comp.enqueue_or_steer_prompt("blocked", Delivery::Queue, 1_040);
        assert!(matches!(
            effects.first(),
            Some(QueueEffect::BlockedByRevert { .. })
        ));
    }
}
