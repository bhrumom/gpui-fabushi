//! CanonicalComposer view component (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.4).
//!
//! Sub-components & Capabilities:
//! 1. Multi-line text input with IME safety state machine (`ImeSafetyMachine`).
//! 2. Voice hold-to-record gesture state machine (`VoiceGestureMachine`).
//! 3. Attachments drawer (`AttachmentsDrawer`).
//! 4. Formatting bar (`FormattingBar`).
//! 5. Emoji & sticker picker button.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::*;
use gpui::prelude::FluentBuilder;
use gpui_telegram_client::net::hermes_client::HermesCommandDescriptor;

use crate::app::session::send_as_peers::SendAsPeer;
use crate::theme::TdesktopThemePalette;
use crate::views::composer::attachments_drawer::ComposerAttachMiniApp;
use crate::views::composer::bot_keyboard::BotKeyboardButton;
use crate::views::composer::composer_ui::{
    render_composer_context_banner, render_text_input_strip_openbot_full,
    render_voice_recording_strip, ComposerBarAction, ComposerEditorScrollProps,
    ComposerModelSelectorInfo, OPENBOT_COMPOSER_EDITOR_MAX_HEIGHT_PX,
    OPENBOT_COMPOSER_WRAP_THRESHOLD_PX,
};
use crate::views::composer::editor_state::ComposerEditorState;
use crate::views::composer::field_autocomplete::MentionRow;
use crate::views::composer::popups_ui::{
    render_attachments_drawer_with_apps, render_formatting_toolbar, render_send_options_popup,
    ComposerOpenBotAddAction,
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

fn default_hermes_slash_commands() -> Vec<HermesSlashOption> {
    let entries: &[(&str, &[&str], &str, &str, &str, bool)] = &[
        ("help", &["h", "?"], "/help [command]", "Session", "List Fabushi slash commands & help", true),
        ("new", &["reset"], "/new [title]", "Session", "Start a new Fabushi agent session", true),
        ("clear", &[], "/clear", "Session", "Clear messages in the active session", false),
        ("compact", &["compress"], "/compact [focus]", "Session", "Compress conversation context window", true),
        ("undo", &[], "/undo", "Session", "Undo last turn and restore session state", false),
        ("rollback", &[], "/rollback [steps]", "Safety & Control", "Rollback file checkpoints from recent turns", true),
        ("branch", &[], "/branch [name]", "Session", "Fork current session into a new branch", true),
        ("branches", &[], "/branches", "Session", "List all branches in current session", false),
        ("checkout", &[], "/checkout <branch>", "Session", "Switch to an existing session branch", true),
        ("search", &[], "/search <query>", "Inspection & Export", "FTS5 search across past Fabushi sessions", true),
        ("history", &[], "/history [limit]", "Inspection & Export", "Show current session message history", true),
        ("sessions", &[], "/sessions", "Session", "List recent Fabushi sessions", false),
        ("export", &["save"], "/export [sharegpt|openai|anthropic]", "Inspection & Export", "Export session transcript", true),
        ("usage", &["cost"], "/usage", "Inspection & Export", "Show token usage & estimated cost summary", false),
        ("insights", &[], "/insights [days]", "Inspection & Export", "Show workspace productivity & tool insights", true),
        ("status", &[], "/status", "Inspection & Export", "Show Fabushi runtime health & active config", false),
        ("doctor", &[], "/doctor", "Inspection & Export", "Run Fabushi diagnostics & provider checks", false),
        ("model", &[], "/model <name>", "Model & Provider", "Switch active LLM model", true),
        ("provider", &[], "/provider <id>", "Model & Provider", "Switch active provider / fallback chain", true),
        ("api-mode", &[], "/api-mode <chat_completions|codex_responses|anthropic_messages|local_hermes>", "Model & Provider", "Select API transport mode", true),
        ("toolsets", &[], "/toolsets [preset|toggle]", "Tools & Skills", "Inspect or toggle the 28 Fabushi toolsets", true),
        ("tools", &[], "/tools", "Tools & Skills", "List active tools in current session", false),
        ("skills", &[], "/skills [filter]", "Tools & Skills", "Browse installed SKILL.md skills", true),
        ("skill", &[], "/skill <view|create|enable|disable> <name>", "Tools & Skills", "Inspect or manage a specific SKILL.md", true),
        ("learn", &[], "/learn <skill_name>", "Tools & Skills", "Extract reusable skill from current session", true),
        ("memory", &[], "/memory [add|replace|remove|clear]", "Memory & Persona", "View or edit MEMORY.md bounded facts", true),
        ("soul", &[], "/soul [prompt]", "Memory & Persona", "Inspect or update SOUL.md bot persona", true),
        ("user", &[], "/user [facts]", "Memory & Persona", "View or edit USER.md profile memory", true),
        ("reload-memory", &[], "/reload-memory", "Memory & Persona", "Refresh frozen session memory snapshot", false),
        ("honcho", &[], "/honcho [query|on|off]", "Memory & Persona", "Query or toggle Honcho dialectic memory", true),
        ("cron", &["jobs"], "/cron [list|create|run|delete]", "Workflow & Automation", "Manage scheduled cron automations", true),
        ("heartbeat", &[], "/heartbeat [on|off|secs]", "Workflow & Automation", "Configure periodic heartbeat check-ins", true),
        ("kanban", &["board"], "/kanban [board|add|move]", "Workflow & Automation", "Open or manage agent Kanban task board", true),
        ("goal", &[], "/goal <objective>", "Workflow & Automation", "Run autonomous multi-step /goal loop", true),
        ("moa", &[], "/moa <prompt>", "Workflow & Automation", "Mixture-of-Agents multi-model synthesis", true),
        ("approve", &[], "/approve <id> [once|session|permanent]", "Safety & Control", "Approve a pending dangerous command request", true),
        ("deny", &[], "/deny <id> [reason]", "Safety & Control", "Deny a pending dangerous command request", true),
        ("yolo", &[], "/yolo [on|off]", "Safety & Control", "Toggle autonomous tool approval bypass", true),
        ("permissions", &[], "/permissions", "Safety & Control", "Show pending command approvals & policy", false),
        ("queue", &[], "/queue <prompt>", "Safety & Control", "Queue follow-up prompt after active turn", true),
        ("steer", &[], "/steer <guidance>", "Safety & Control", "Steer active agent turn mid-flight", true),
        ("interrupt", &["stop"], "/interrupt", "Safety & Control", "Interrupt current agent turn or TTS", false),
        ("voice", &["talk"], "/talk", "Modes & UI", "Launch full-duplex AI Talk Mode", false),
        ("computer", &[], "/computer", "Modes & UI", "Open Remote Computer Workbench", false),
        ("browser", &[], "/browser [url]", "Modes & UI", "Inspect or control browser automation", true),
        ("mcp", &[], "/mcp [status|call]", "Tools & Skills", "Inspect connected MCP servers & tools", true),
        ("diff", &[], "/diff", "Inspection & Export", "Show workspace git diff summary", false),
        ("context", &[], "/context", "Inspection & Export", "Show context budget & @file/@dir bindings", false),
        ("verbose", &[], "/verbose [on|off]", "Modes & UI", "Toggle verbose tool call streaming", true),
        ("reasoning", &[], "/reasoning [on|off|budget]", "Model & Provider", "Configure chain-of-thought reasoning", true),
        ("debug", &[], "/debug [on|off]", "Inspection & Export", "Toggle raw turn debug telemetry", true),
        ("config", &[], "/config", "Modes & UI", "Open Fabushi Agent Studio configuration", false),
        ("version", &[], "/version", "Inspection & Export", "Print Fabushi Rust engine build info", false),
    ];
    let mut out = Vec::with_capacity(64);
    for (name, aliases, syntax, cat, desc, accepts_args) in entries {
        out.push(HermesSlashOption {
            name: (*name).to_string(),
            slash_name: format!("/{}", name),
            aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
            syntax: (*syntax).to_string(),
            category: (*cat).to_string(),
            description: (*desc).to_string(),
            accepts_args: *accepts_args,
        });
        for alias in *aliases {
            if *alias == "?" || *alias == "h" {
                continue;
            }
            out.push(HermesSlashOption {
                name: (*alias).to_string(),
                slash_name: format!("/{}", alias),
                aliases: vec![(*name).to_string()],
                syntax: format!("/{} (alias for /{})", alias, name),
                category: (*cat).to_string(),
                description: (*desc).to_string(),
                accepts_args: *accepts_args,
            });
        }
    }
    out
}

pub fn extract_context_reference_badges(text: &str) -> Vec<(&'static str, String, u32)> {
    let mut badges = Vec::new();
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | ']' | '"' | '\''));
        if let Some(rest) = tok.strip_prefix("@file") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("FILE", tok.to_string(), 0x2AABEE));
            }
        } else if let Some(rest) = tok.strip_prefix("@dir") {
            if rest.is_empty() || rest.starts_with(':') {
                badges.push(("DIR", tok.to_string(), 0x27AE60));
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

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.ime_machine = ImeSafetyMachine::with_text(text);
        if self.ime_machine.text().is_empty() {
            self.wrapped_expanded_sticky = false;
            self.measured_editor_height.set(0.0);
            self.editor_scroll_handle.set_offset(Point::default());
        }
        self.sync_bot_menu_compact_state(None);
    }

    pub fn text(&self) -> &str {
        self.ime_machine.text()
    }

    pub fn clear(&mut self) {
        self.ime_machine.clear();
        self.editor.selection_anchor = None;
        self.wrapped_expanded_sticky = false;
        self.measured_editor_height.set(0.0);
        self.editor_scroll_handle.set_offset(Point::default());
        self.last_caret_scroll_sig = (0, 0, 0);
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
        self.voice_gesture.on_press_end();
    }

    pub fn lock_voice_recording(&mut self) {
        self.voice_gesture.lock();
    }

    pub fn cancel_voice_recording(&mut self) {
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
        let cursor = self.ime_machine.cursor_index;
        let selection = self.editor.selected_range(cursor);
        let preedit = self.ime_machine.preedit_text().map(str::to_string);
        let is_recording = self.voice_gesture.is_recording();

        let context_badges = extract_context_reference_badges(&text);
        let ac_popup = self.render_autocomplete_overlay(&text, cursor, cx);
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
            sticky_expanded: self.wrapped_expanded_sticky,
            scroll_caret_into_view,
        };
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
                this.handle_key_down(ev, cx);
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.voice_gesture.is_recording() && !this.voice_gesture.is_locked() {
                    this.handle_bar_action(ComposerBarAction::MoveVoice(ev.position), cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.voice_gesture.is_recording() && !this.voice_gesture.is_locked() {
                    this.handle_bar_action(ComposerBarAction::EndVoice, cx);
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
            .when_some(ac_popup, |el, pop| el.child(wrap_center(pop, false)))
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
                let show_web_menu = !self.is_compose_isolated && self.bot_menu_controls.is_active;
                let show_slash_btn = cmp_strip_layout.detached_slash_present
                    && !self.is_compose_isolated
                    && (!self.bot_slash_commands.is_empty() || self.hermes_slash_enabled);
                let bot_menu_view = if show_web_menu && show_slash_btn {
                    let menu_ent = self.ensure_bot_menu_entity(cx);
                    let label = self.bot_menu_controls.text.clone();
                    menu_ent.update(cx, |ctrl, _| {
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
