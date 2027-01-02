//! Submodule: crates/fabushi_desktop/src/components/ui
pub mod boxes;
pub mod chat;
pub mod controls;
pub mod effects;
pub mod image;
pub mod layers;
pub mod text;
pub mod widgets;
pub mod power_saving;
pub use power_saving::PowerSaving;
pub mod text_input_controller;
pub use text_input_controller::{
    delete_prev_word, pop_last_char, sanitize_paste_text, utf16_len, utf16_offset_to_utf8,
    TextInputController,
};
pub mod text_input_display;
pub use text_input_display::{
    active_shell_ime_preedit_for, blinking_caret, blinking_caret_preserving_preedit,
    clamp_ime_bounds_to_viewport, clear_active_shell_ime_preedit, compute_caret_blink_phase,
    compute_empty_single_line_positions, compute_single_line_horizontal_layout,
    effective_ime_container_bounds, evaluate_and_schedule_caret_blink, notify_caret_activity,
    record_ime_caret_anchor, record_ime_preedit_anchor, render_single_line_input_text,
    render_unified_centered_single_line_input, render_unified_multiline_input,
    render_unified_scrollable_multiline_input, render_unified_single_line_input,
    resolve_ime_bounds_for_window, set_active_shell_ime_preedit, unified_input_colors,
    ImeAnchorKey, SingleLineInputProps, UnifiedInputColors, CARET_BLINK_HALF_PERIOD_MS,
};
pub mod unified_text_edit;
pub use unified_text_edit::{
    TextDragMode, UnifiedInputSnapshot, UnifiedKeyOutcome, UnifiedShortcutOutcome,
    UnifiedTextEditState, UnifiedTextInputRegistry, closest_utf8_index_for_x,
    compute_single_line_caret_scroll, display_byte_to_raw_byte, raw_byte_to_display_byte,
    strip_marked_utf16_offset, unified_input_begin_mouse_selection, unified_input_combined_text,
    unified_input_edit, unified_input_finish_mouse_selection, unified_input_force_reset,
    unified_input_is_dragging, unified_input_marked_utf16_range,
    unified_input_reset_on_focus_change,
    unified_input_select_all, unified_input_selected_text, unified_input_snapshot,
    unified_input_update_mouse_selection, unified_input_update_scroll_x,
    unified_input_utf16_selection, unified_input_wheel_scroll_x, unified_input_with_mut,
};
pub mod unread_counter_format;
pub use unread_counter_format::UnreadCounterFormat;
