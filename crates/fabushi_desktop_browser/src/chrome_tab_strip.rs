//! Chrome-aligned single-row Tab Strip layout engine, content visibility rules,
//! separator logic, and hover-card tooltip view shared by both:
//! - the docked / maximized Right Side Panel header (`shell_bot_fusion.rs`), and
//! - the standalone Browser Full View top bar (`openbot_full_view.rs`).
//!
//! Mirrors Chromium's desktop TabStrip architecture (`Chrome Refresh 2023` +
//! `chrome/browser/ui/views/tabs/tab_strip_layout.cc` + `tab.cc`):
//! 1. **Single-row, all-visible**: ALL open tabs stay on one horizontal row — tabs
//!    shrink smoothly instead of hiding behind an overflow dropdown (`hidden_count == 0`).
//! 2. **Active tab width priority**: Under crowding, the active tab preserves a wider
//!    minimum width (`CHROME_TAB_MIN_ACTIVE_WIDTH_PX`) than inactive tabs so it always
//!    stays clearly identifiable and closable.
//! 3. **Progressive element visibility**: Wide tabs show `[favicon][title][×]`; medium
//!    inactive tabs hide `×` to prevent accidental closes while switching; narrow inactive
//!    tabs collapse cleanly to centered favicons; ultra-narrow active tabs prioritize `×`.
//! 4. **Chrome hairline dividers**: `1px × 16px` vertical dividers appear between adjacent
//!    inactive tabs and disappear immediately beside the active tab or hovered tab.
//! 5. **Rapid tab closure width lock**: Closing a tab locks remaining tab widths until the
//!    pointer leaves the strip (or a tab is added / panel resized) so consecutive `×`
//!    buttons slide directly under the cursor.

use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::theme::openbot_palette::OpenBotPalette;

/// Total height of the Chrome-aligned top tab strip (`38px`).
pub const CHROME_TAB_STRIP_HEIGHT_PX: f32 = 38.0;
/// Connected active tab height (flush with the bottom edge of the `38px` strip).
pub const CHROME_TAB_ACTIVE_HEIGHT_PX: f32 = 32.0;
/// Floating inactive tab height (centered vertically with `4px` bottom margin).
pub const CHROME_TAB_INACTIVE_HEIGHT_PX: f32 = 28.0;
/// Chrome Refresh 2023 top corner radius for the active tab.
pub const CHROME_TAB_TOP_RADIUS_PX: f32 = 10.0;
/// Inverted concave bottom fillet radius connecting the active tab into the toolbar.
pub const CHROME_TAB_FILLET_RADIUS_PX: f32 = 8.0;
/// Chrome vertical divider height between adjacent inactive tabs.
pub const CHROME_TAB_DIVIDER_HEIGHT_PX: f32 = 16.0;
/// Circular New Tab (`+`) button diameter matching Chrome Refresh 2023.
pub const CHROME_TAB_NTB_SIZE_PX: f32 = 28.0;

/// Chromium `kStandardWidth` for wide / maximized browser windows.
pub const CHROME_TAB_STANDARD_WIDTH_FULL_PX: f32 = 240.0;
/// Standard maximum width in the docked split side panel.
pub const CHROME_TAB_STANDARD_WIDTH_SIDE_PANEL_PX: f32 = 188.0;
/// Minimum active tab width before extreme proportional compression.
pub const CHROME_TAB_MIN_ACTIVE_WIDTH_PX: f32 = 64.0;
/// Minimum inactive tab width (favicon-only mode) before extreme proportional compression.
pub const CHROME_TAB_MIN_INACTIVE_WIDTH_PX: f32 = 32.0;
/// Minimum floor per tab when extreme tab counts pack into a narrow panel.
pub const CHROME_TAB_ULTRA_MIN_WIDTH_PX: f32 = 14.0;

/// Threshold at or above which non-hovered inactive tabs keep their `×` close button visible
/// (matching Chromium's ~104px threshold).
pub const CHROME_TAB_INACTIVE_CLOSE_ALWAYS_PX: f32 = 104.0;
/// Threshold at or above which hovering an inactive tab reveals its `×` close button.
/// Below this width, inactive tabs hide `×` even on hover so clicking always switches cleanly
/// without accidental closes (users can still middle-click or right-click to close).
pub const CHROME_TAB_INACTIVE_CLOSE_HOVER_PX: f32 = 80.0;
/// Minimum width at which an inactive tab shows truncated title text beside its favicon.
pub const CHROME_TAB_INACTIVE_TITLE_MIN_PX: f32 = 54.0;
/// Minimum width at which an active tab shows truncated title text between favicon and `×`.
pub const CHROME_TAB_ACTIVE_TITLE_MIN_PX: f32 = 72.0;
/// Minimum width at which an active tab shows both favicon and `×`; below this, Chrome shows `×`.
pub const CHROME_TAB_ACTIVE_ICON_AND_CLOSE_MIN_PX: f32 = 44.0;

/// Input parameters for computing a single-row Chrome tab strip layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromeTabStripParams {
    pub tab_count: usize,
    pub active_index: Option<usize>,
    pub available_width_px: f32,
    pub standard_width_px: f32,
    pub min_active_width_px: f32,
    pub min_inactive_width_px: f32,
    /// Optional width cap preserved during Chrome's rapid-close mode until pointer exits strip.
    pub locked_tab_width_px: Option<f32>,
}

impl ChromeTabStripParams {
    pub fn for_side_panel(
        tab_count: usize,
        active_index: Option<usize>,
        available_width_px: f32,
        maximized: bool,
        locked_tab_width_px: Option<f32>,
    ) -> Self {
        Self {
            tab_count,
            active_index,
            available_width_px,
            standard_width_px: if maximized {
                CHROME_TAB_STANDARD_WIDTH_FULL_PX
            } else {
                CHROME_TAB_STANDARD_WIDTH_SIDE_PANEL_PX
            },
            min_active_width_px: CHROME_TAB_MIN_ACTIVE_WIDTH_PX,
            min_inactive_width_px: CHROME_TAB_MIN_INACTIVE_WIDTH_PX,
            locked_tab_width_px,
        }
    }

    pub fn for_full_browser(
        tab_count: usize,
        active_index: Option<usize>,
        available_width_px: f32,
        locked_tab_width_px: Option<f32>,
    ) -> Self {
        Self {
            tab_count,
            active_index,
            available_width_px,
            standard_width_px: CHROME_TAB_STANDARD_WIDTH_FULL_PX,
            min_active_width_px: CHROME_TAB_MIN_ACTIVE_WIDTH_PX,
            min_inactive_width_px: CHROME_TAB_MIN_INACTIVE_WIDTH_PX,
            locked_tab_width_px,
        }
    }
}

/// Output of [`compute_chrome_tab_strip_layout`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChromeTabStripLayout {
    /// Width in logical pixels for every tab `0..tab_count` (ALWAYS same length as `tab_count`).
    pub tab_widths_px: Vec<f32>,
    /// Computed width of the active tab (or standard width if 0 tabs).
    pub active_width_px: f32,
    /// Computed width of every inactive tab (uniform to prevent 1px close-button asymmetry).
    pub inactive_width_px: f32,
    /// Sum of `tab_widths_px` — guaranteed `<= available_width_px` whenever `available_width_px`
    /// can fit at least `tab_count` minimal slots.
    pub total_tabs_width_px: f32,
}

impl ChromeTabStripLayout {
    pub fn width_for(&self, index: usize) -> f32 {
        self.tab_widths_px
            .get(index)
            .copied()
            .unwrap_or(self.inactive_width_px)
    }
}

/// Computes exact Chrome-style single-row widths for all `params.tab_count` tabs.
///
/// Invariants:
/// - `tab_widths_px.len() == params.tab_count` (ZERO tabs ever hidden/omitted).
/// - All inactive tabs receive the exact same integer pixel width (no 1px asymmetry).
/// - Active tab width is always `>= inactive_width_px`.
/// - Total width never exceeds `available_width_px` (so the trailing `+` New Tab button
///   is never pushed out of view), even with 25 tabs in a narrow split panel.
pub fn compute_chrome_tab_strip_layout(params: ChromeTabStripParams) -> ChromeTabStripLayout {
    let standard_w = if params.standard_width_px.is_finite() && params.standard_width_px >= 64.0 {
        params.standard_width_px
    } else {
        CHROME_TAB_STANDARD_WIDTH_SIDE_PANEL_PX
    };
    let min_active_w = if params.min_active_width_px.is_finite() && params.min_active_width_px >= 24.0
    {
        params.min_active_width_px.min(standard_w)
    } else {
        CHROME_TAB_MIN_ACTIVE_WIDTH_PX.min(standard_w)
    };
    let min_inactive_w =
        if params.min_inactive_width_px.is_finite() && params.min_inactive_width_px >= 16.0 {
            params.min_inactive_width_px.min(min_active_w)
        } else {
            CHROME_TAB_MIN_INACTIVE_WIDTH_PX.min(min_active_w)
        };

    if params.tab_count == 0 {
        return ChromeTabStripLayout {
            tab_widths_px: Vec::new(),
            active_width_px: standard_w,
            inactive_width_px: standard_w,
            total_tabs_width_px: 0.0,
        };
    }

    let avail = if params.available_width_px.is_finite() && params.available_width_px > 0.0 {
        params.available_width_px
    } else {
        standard_w
    };
    let effective_standard = match params.locked_tab_width_px {
        Some(locked) if locked.is_finite() && locked >= CHROME_TAB_ULTRA_MIN_WIDTH_PX => {
            standard_w.min(locked)
        }
        _ => standard_w,
    };

    let n = params.tab_count;
    let active_idx = params.active_index.filter(|&i| i < n);
    let has_active = active_idx.is_some();

    let (active_w, inactive_w) = if n == 1 {
        let single_w = avail.min(effective_standard).floor().max(1.0);
        (single_w, single_w)
    } else {
        let equal_share = avail / (n as f32);
        let desired = equal_share.min(effective_standard);
        let eff_min_active = min_active_w.min(effective_standard);
        let eff_min_inactive = min_inactive_w.min(effective_standard);

        // Chromium `CalculateNormalTabWidths`: give active tab at least `eff_min_active`,
        // then recompute remaining inactive tabs' share.
        let mut act_w = desired.max(eff_min_active);
        let inactive_desired = if has_active && act_w > desired {
            (avail - act_w) / ((n - 1) as f32)
        } else {
            desired
        };
        let mut inact_w = inactive_desired.max(eff_min_inactive);

        let total_needed = if has_active {
            act_w + inact_w * ((n - 1) as f32)
        } else {
            inact_w * (n as f32)
        };

        if total_needed > avail {
            // Crowded single-row fallback: keep every tab on ONE row and keep total <= avail.
            let min_inact_total = eff_min_inactive * (n as f32);
            if has_active && min_inact_total <= avail {
                // Keep inactive tabs at `eff_min_inactive` and give remaining budget to active tab.
                inact_w = eff_min_inactive.floor().max(1.0);
                act_w = (avail - inact_w * ((n - 1) as f32))
                    .floor()
                    .max(inact_w);
            } else if has_active {
                // Ultra-crowded (e.g. 15-25 tabs in a 320px split panel): scale proportionally
                // with a subtle boost for the active tab so it remains easier to spot & close.
                let boost = 0.35_f32;
                let raw_inact = (avail / ((n as f32) + boost)).floor().max(1.0);
                let raw_act = (avail - raw_inact * ((n - 1) as f32))
                    .floor()
                    .max(raw_inact);
                inact_w = raw_inact;
                act_w = raw_act;
            } else {
                let raw_eq = (avail / (n as f32)).floor().max(1.0);
                inact_w = raw_eq;
                act_w = raw_eq;
            }
        } else {
            // Floor to integer pixels so identical inactive tabs have uniform width (preventing
            // 1px close-button asymmetry) while guaranteeing `sum <= avail`.
            inact_w = inact_w.floor().max(1.0);
            act_w = if has_active {
                let max_act = (avail - inact_w * ((n - 1) as f32)).floor().max(inact_w);
                act_w.floor().clamp(inact_w, max_act)
            } else {
                inact_w
            };
        }

        (act_w, inact_w)
    };

    let mut widths = Vec::with_capacity(n);
    let mut total = 0.0_f32;
    for i in 0..n {
        let w = if active_idx == Some(i) {
            active_w
        } else {
            inactive_w
        };
        widths.push(w);
        total += w;
    }

    ChromeTabStripLayout {
        tab_widths_px: widths,
        active_width_px: active_w,
        inactive_width_px: inactive_w,
        total_tabs_width_px: total,
    }
}

/// Progressive content visibility policy inside an individual Chrome tab
/// (mirrors Chromium `Tab::UpdateIconVisibility`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromeTabContentPolicy {
    pub show_icon: bool,
    pub show_title: bool,
    pub show_close: bool,
    pub center_single_item: bool,
    pub horizontal_padding_px: f32,
    pub content_gap_px: f32,
}

/// Computes which elements (`icon`, `title`, `close`) fit cleanly inside a Chrome tab
/// at `tab_width_px`, following Chromium's rules to avoid clipping icons or causing
/// accidental tab closures on narrow inactive tabs.
pub fn compute_chrome_tab_content_policy(
    tab_width_px: f32,
    is_active: bool,
    is_hovered: bool,
    is_closable: bool,
) -> ChromeTabContentPolicy {
    let w = if tab_width_px.is_finite() {
        tab_width_px.max(0.0)
    } else {
        0.0
    };

    if is_active {
        let show_close = is_closable && w >= 20.0;
        let show_icon = if show_close {
            w >= CHROME_TAB_ACTIVE_ICON_AND_CLOSE_MIN_PX
        } else {
            w >= 18.0
        };
        let show_title = if show_close {
            w >= CHROME_TAB_ACTIVE_TITLE_MIN_PX
        } else {
            w >= CHROME_TAB_INACTIVE_TITLE_MIN_PX
        };
        let center_single_item = !show_title && !(show_icon && show_close);
        let horizontal_padding_px = if w >= CHROME_TAB_INACTIVE_CLOSE_ALWAYS_PX {
            10.0
        } else if show_title {
            7.0
        } else if show_icon && show_close {
            5.0
        } else {
            2.0
        };
        let content_gap_px = if show_title { 6.0 } else { 3.0 };
        ChromeTabContentPolicy {
            show_icon,
            show_title,
            show_close,
            center_single_item,
            horizontal_padding_px,
            content_gap_px,
        }
    } else {
        let show_close = is_closable
            && (w >= CHROME_TAB_INACTIVE_CLOSE_ALWAYS_PX
                || (is_hovered && w >= CHROME_TAB_INACTIVE_CLOSE_HOVER_PX));
        let show_icon = w >= 16.0;
        let show_title = if show_close {
            w >= CHROME_TAB_INACTIVE_CLOSE_HOVER_PX
        } else {
            w >= CHROME_TAB_INACTIVE_TITLE_MIN_PX
        };
        let center_single_item = !show_title && !show_close;
        let horizontal_padding_px = if w >= CHROME_TAB_INACTIVE_CLOSE_ALWAYS_PX {
            10.0
        } else if show_title {
            7.0
        } else if w >= 30.0 {
            4.0
        } else {
            2.0
        };
        let content_gap_px = if show_title { 6.0 } else { 2.0 };
        ChromeTabContentPolicy {
            show_icon,
            show_title,
            show_close,
            center_single_item,
            horizontal_padding_px,
            content_gap_px,
        }
    }
}

/// Chrome Refresh 2023 vertical hairline separator visibility rule:
/// Shows a `1px × 16px` vertical divider on the trailing edge of tab `index` if and only if:
/// - tab `index` is neither active nor hovered, AND
/// - tab `index + 1` (if any) is neither active nor hovered.
///
/// For the last tab (`index + 1 == tab_count`), a trailing divider is shown before the `+`
/// New Tab button when the last tab is neither active nor hovered (matching Chrome Refresh 2023).
pub fn should_show_chrome_tab_trailing_divider(
    index: usize,
    tab_count: usize,
    active_index: Option<usize>,
    hovered_index: Option<usize>,
) -> bool {
    if index >= tab_count {
        return false;
    }
    if active_index == Some(index) || hovered_index == Some(index) {
        return false;
    }
    if index + 1 < tab_count {
        let next = index + 1;
        if active_index == Some(next) || hovered_index == Some(next) {
            return false;
        }
    }
    true
}

/// Stable 64-bit FNV-1a hash used to key GPUI tab `ElementId`s by logical tab key instead of
/// positional index, ensuring GPUI `element_state` (including `pending_mouse_down` for drag
/// and click tracking) survives activation and sibling tab insertions/removals.
pub fn stable_tab_element_id_hash(key: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Lightweight Chrome-style Tab Hover Card tooltip view showing the full tab title and
/// optional domain/subtitle on hover (especially helpful when many tabs shrink to favicons).
pub struct ChromeTabHoverCardView {
    title: String,
    subtitle: String,
    is_dark: bool,
    bg_surface: Rgba,
    border: Rgba,
    text_primary: Rgba,
    text_muted: Rgba,
}

impl ChromeTabHoverCardView {
    pub fn new(title: String, subtitle: String, ob: &OpenBotPalette) -> Self {
        Self {
            title,
            subtitle,
            is_dark: ob.scheme.is_dark(),
            bg_surface: ob.bg_surface(),
            border: ob.border_strong_hairline(),
            text_primary: ob.text_primary(),
            text_muted: ob.text_muted(),
        }
    }
}

impl Render for ChromeTabHoverCardView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let shadow_color = if self.is_dark {
            rgba(0x00000066)
        } else {
            rgba(0x00000022)
        };
        div()
            .mt(px(6.0))
            .max_w(px(260.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(8.0))
            .bg(self.bg_surface)
            .border_1()
            .border_color(self.border)
            .shadow(vec![BoxShadow {
                color: shadow_color.into(),
                offset: point(px(0.0), px(4.0)),
                blur_radius: px(12.0),
                spread_radius: px(0.0),
            }])
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .truncate()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.text_primary)
                    .child(self.title.clone()),
            )
            .when(!self.subtitle.trim().is_empty(), |el| {
                el.child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(self.text_muted)
                        .child(self.subtitle.clone()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn single_row_never_omits_tabs_and_never_exceeds_available_width() {
        for avail in [220.0_f32, 290.0, 360.0, 440.0, 900.0, 1440.0] {
            for count in 1..=25 {
                let active = Some(count / 2);
                let layout = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_side_panel(
                    count,
                    active,
                    avail,
                    avail >= 800.0,
                    None,
                ));
                assert_eq!(
                    layout.tab_widths_px.len(),
                    count,
                    "all {count} tabs must stay visible in one row at avail={avail}"
                );
                assert!(
                    layout.total_tabs_width_px <= avail + 0.01,
                    "total width {} must never exceed avail {} (count={count})",
                    layout.total_tabs_width_px,
                    avail
                );
                assert!(
                    layout.active_width_px >= layout.inactive_width_px,
                    "active tab {} must be >= inactive tab {} (count={count}, avail={avail})",
                    layout.active_width_px,
                    layout.inactive_width_px
                );
                // All inactive tabs must share identical width (no 1px asymmetry)
                for (idx, &w) in layout.tab_widths_px.iter().enumerate() {
                    if Some(idx) != active {
                        assert_eq!(
                            w, layout.inactive_width_px,
                            "inactive tab {idx} width drifted from uniform inactive width"
                        );
                    }
                }
            }
        }
    }

    #[std::prelude::v1::test]
    fn three_tabs_in_default_440px_side_panel_all_show_readable_titles() {
        // In a 440px side panel, ~290px is available for tabs.
        // All 3 tabs must appear side-by-side (~96px each) with icons AND titles.
        let layout = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_side_panel(
            3,
            Some(1),
            290.0,
            false,
            None,
        ));
        assert_eq!(layout.tab_widths_px.len(), 3);
        assert!(layout.active_width_px >= 90.0);
        assert!(layout.inactive_width_px >= 90.0);

        let active_policy =
            compute_chrome_tab_content_policy(layout.active_width_px, true, false, true);
        assert!(active_policy.show_icon);
        assert!(active_policy.show_title);
        assert!(active_policy.show_close);

        let inactive_policy =
            compute_chrome_tab_content_policy(layout.inactive_width_px, false, false, true);
        assert!(inactive_policy.show_icon);
        assert!(inactive_policy.show_title);
        // At 96px (< 104px threshold), non-hovered inactive tab hides `×` to prevent accidental close!
        assert!(!inactive_policy.show_close);
        // Hovering at 96px (>= 80px) reveals `×`.
        let hovered_inactive =
            compute_chrome_tab_content_policy(layout.inactive_width_px, false, true, true);
        assert!(hovered_inactive.show_close);
    }

    #[std::prelude::v1::test]
    fn narrow_inactive_tabs_collapse_to_favicon_and_prevent_accidental_close() {
        // 8 tabs in a 290px split panel: active keeps 64px, inactive shrinks to 32px favicon-only.
        let layout = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_side_panel(
            8,
            Some(2),
            290.0,
            false,
            None,
        ));
        assert_eq!(layout.tab_widths_px.len(), 8);
        assert!(layout.active_width_px >= 60.0);
        assert!(layout.inactive_width_px >= 32.0);
        assert!(layout.total_tabs_width_px <= 290.0);

        let inact_hover =
            compute_chrome_tab_content_policy(layout.inactive_width_px, false, true, true);
        assert!(inact_hover.show_icon);
        assert!(!inact_hover.show_title);
        assert!(
            !inact_hover.show_close,
            "narrow inactive tab must NOT show close button on hover to prevent accidental closing"
        );
        assert!(inact_hover.center_single_item);

        let act = compute_chrome_tab_content_policy(layout.active_width_px, true, false, true);
        assert!(act.show_icon);
        assert!(act.show_close);
    }

    #[std::prelude::v1::test]
    fn chrome_dividers_hide_adjacent_to_active_and_hovered_tabs() {
        // 4 tabs: active = 1, hovered = 3
        // Tab 0 (inactive) -> next is active (1) -> NO divider
        assert!(!should_show_chrome_tab_trailing_divider(0, 4, Some(1), Some(3)));
        // Tab 1 (active) -> NO divider
        assert!(!should_show_chrome_tab_trailing_divider(1, 4, Some(1), Some(3)));
        // Tab 2 (inactive) -> next is hovered (3) -> NO divider
        assert!(!should_show_chrome_tab_trailing_divider(2, 4, Some(1), Some(3)));
        // Tab 3 (hovered) -> NO divider
        assert!(!should_show_chrome_tab_trailing_divider(3, 4, Some(1), Some(3)));

        // 4 tabs: active = 0, hovered = None
        // Tab 0 (active) -> NO divider
        assert!(!should_show_chrome_tab_trailing_divider(0, 4, Some(0), None));
        // Tab 1 (inactive), next 2 (inactive) -> SHOW divider
        assert!(should_show_chrome_tab_trailing_divider(1, 4, Some(0), None));
        // Tab 2 (inactive), next 3 (inactive) -> SHOW divider
        assert!(should_show_chrome_tab_trailing_divider(2, 4, Some(0), None));
        // Tab 3 (last, inactive, not hovered) -> SHOW trailing divider before `+`
        assert!(should_show_chrome_tab_trailing_divider(3, 4, Some(0), None));
    }

    #[std::prelude::v1::test]
    fn rapid_close_width_lock_keeps_remaining_tabs_aligned_under_cursor() {
        let before = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_full_browser(
            6,
            Some(2),
            900.0,
            None,
        ));
        assert_eq!(before.inactive_width_px, 150.0);

        // User closes a tab -> 5 tabs remain, locked at 150px so next tab slides directly under cursor
        let during_close = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_full_browser(
            5,
            Some(2),
            900.0,
            Some(before.inactive_width_px),
        ));
        assert_eq!(during_close.inactive_width_px, 150.0);
        assert_eq!(during_close.active_width_px, 150.0);

        // Pointer leaves tab strip -> lock cleared -> 5 tabs smoothly expand to 180px
        let after_leave = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_full_browser(
            5,
            Some(2),
            900.0,
            None,
        ));
        assert_eq!(after_leave.inactive_width_px, 180.0);
    }

    #[std::prelude::v1::test]
    fn guards_non_finite_and_zero_inputs() {
        let empty = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_side_panel(
            0,
            None,
            f32::NAN,
            false,
            Some(f32::INFINITY),
        ));
        assert!(empty.tab_widths_px.is_empty());
        assert!(empty.active_width_px.is_finite());

        let nan_avail = compute_chrome_tab_strip_layout(ChromeTabStripParams::for_side_panel(
            3,
            Some(0),
            f32::NAN,
            false,
            Some(f32::NEG_INFINITY),
        ));
        assert_eq!(nan_avail.tab_widths_px.len(), 3);
        assert!(nan_avail.tab_widths_px.iter().all(|w| w.is_finite() && *w > 0.0));
    }
}
