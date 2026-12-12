//! Submodule: crates/gpui_telegram_desktop/src/components/ui
pub mod boxes;
pub mod chat;
pub mod controls;
pub mod effects;
pub mod image;
pub mod layers;
pub mod peer;
pub mod text;
pub mod widgets;
pub mod cached_round_corners;
pub use cached_round_corners::CachedRoundCorners;
pub mod color_contrast;
pub use color_contrast::ColorContrast;
pub mod color_int_conversion;
pub use color_int_conversion::ColorIntConversion;
pub mod countryinput;
pub use countryinput::Countryinput;
pub mod dynamic_thumbnails;
pub use dynamic_thumbnails::DynamicThumbnails;
pub mod empty_userpic;
pub use empty_userpic::EmptyUserpic;
pub mod filter_icon_panel;
pub use filter_icon_panel::FilterIconPanel;
pub mod filter_icons;
pub use filter_icons::FilterIcons;
pub mod grouped_layout;
pub use grouped_layout::GroupedLayout;
pub mod grouped_layout_geometry;
pub use grouped_layout_geometry::GroupedLayoutGeometry;
pub mod item_text_options;
pub use item_text_options::ItemTextOptions;
pub mod new_badges;
pub use new_badges::NewBadges;
pub mod passcode_strength;
pub use passcode_strength::PasscodeStrength;
pub mod passcode_strength_translit;
pub use passcode_strength_translit::PasscodeStrengthTranslit;
pub mod power_saving;
pub use power_saving::PowerSaving;
pub mod resize_area;
pub use resize_area::ResizeArea;
pub mod rows_scroll_cache;
pub use rows_scroll_cache::RowsScrollCache;
pub mod search_field_controller;
pub use search_field_controller::SearchFieldController;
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
pub mod top_background_gradient;
pub use top_background_gradient::TopBackgroundGradient;
pub mod ui_pch;
pub use ui_pch::UiPch;
pub mod unread_badge;
pub use unread_badge::UnreadBadge;
pub mod unread_badge_paint;
pub use unread_badge_paint::UnreadBadgePaint;
pub mod unread_counter_format;
pub use unread_counter_format::UnreadCounterFormat;
pub mod userpic_view;
pub use userpic_view::UserpicView;
pub mod vertical_list;
pub use vertical_list::VerticalList;
pub mod webview_helpers;
pub use webview_helpers::WebviewHelpers;
pub mod window_palette;
pub use window_palette::WindowPalette;
