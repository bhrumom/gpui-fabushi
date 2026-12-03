//! Partial message text selection engine & GPUI `SelectableTextElement` for `ConversationStage`.
//!
//! Supports:
//! - Smooth click-and-drag partial selection within a line, across soft-wrapped lines,
//!   and across multiple Markdown blocks (headings, paragraphs, lists, inline code,
//!   fenced code blocks, blockquotes, and GFM tables) inside a single message bubble.
//! - Midpoint glyph snapping for exact character selection (including CJK and emojis).
//! - Double-click word selection (ASCII identifiers & CJK phrases) and triple-click paragraph selection.
//! - Shift+Click selection extension.
//! - Clickable link / mention / hashtag / bot-command / spoiler preservation when clicking without dragging.
//! - Non-overlapping highlight merging with `StyledText::with_highlights` so bold/italic/code/link
//!   formatting stays intact beneath the selection highlight.

use gpui::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

/// A character position inside one rendered text run of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MessageTextCursor {
    pub run_index: usize,
    pub byte_offset: usize,
}

/// Snapshot of a single rendered text run belonging to a message, in reading order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectableTextRunSnapshot {
    pub run_index: usize,
    pub text: String,
    /// Separator inserted before this run when joining multi-run selections
    /// (e.g. `"\n"` across paragraphs/lists/code, `"\t"` across table columns, `" "` inline).
    pub prefix_sep: &'static str,
}

/// Active partial text selection within a single chat message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageTextSelection {
    pub msg_id: u64,
    pub anchor: MessageTextCursor,
    pub head: MessageTextCursor,
    pub is_dragging: bool,
    pub runs: Vec<SelectableTextRunSnapshot>,
}

impl MessageTextSelection {
    /// Returns `(start, end)` ordered so `start <= end`.
    pub fn ordered_range(&self) -> (MessageTextCursor, MessageTextCursor) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// Returns `true` when the selection is collapsed (zero characters selected).
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// Returns the highlighted UTF-8 byte range inside `run_index` of `msg_id`, if any.
    pub fn byte_range_for_run(
        &self,
        msg_id: u64,
        run_index: usize,
        run_text_len: usize,
    ) -> Option<Range<usize>> {
        if self.msg_id != msg_id || self.is_empty() || run_text_len == 0 {
            return None;
        }
        let (start, end) = self.ordered_range();
        if run_index < start.run_index || run_index > end.run_index {
            return None;
        }
        let s = if run_index == start.run_index {
            start.byte_offset.min(run_text_len)
        } else {
            0
        };
        let e = if run_index == end.run_index {
            end.byte_offset.min(run_text_len)
        } else {
            run_text_len
        };
        (s < e).then_some(s..e)
    }

    /// Extracts the currently selected UTF-8 text across one or more runs of this message.
    pub fn selected_text(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let (start, end) = self.ordered_range();
        let mut out = String::new();
        for run in &self.runs {
            if run.run_index < start.run_index || run.run_index > end.run_index {
                continue;
            }
            let len = run.text.len();
            let raw_s = if run.run_index == start.run_index {
                start.byte_offset.min(len)
            } else {
                0
            };
            let raw_e = if run.run_index == end.run_index {
                end.byte_offset.min(len)
            } else {
                len
            };
            let s = floor_char_boundary(&run.text, raw_s);
            let e = floor_char_boundary(&run.text, raw_e);
            if s < e {
                if !out.is_empty() && !run.prefix_sep.is_empty() {
                    out.push_str(run.prefix_sep);
                }
                out.push_str(&run.text[s..e]);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// Live layout handle for one rendered text run in a message, populated during `prepaint`.
#[derive(Clone)]
pub struct MeasuredTextRun {
    pub run_index: usize,
    pub text: SharedString,
    pub prefix_sep: &'static str,
    pub layout: TextLayout,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl MeasuredTextRun {
    pub fn snapshot(&self) -> SelectableTextRunSnapshot {
        SelectableTextRunSnapshot {
            run_index: self.run_index,
            text: self.text.to_string(),
            prefix_sep: self.prefix_sep,
        }
    }
}

/// Deferred link / mention / spoiler click captured on mouse-down and fired on mouse-up
/// only when the user did not drag-select text.
#[derive(Clone)]
pub struct PendingRichTextClick {
    pub msg_id: u64,
    pub position: Point<Pixels>,
    pub action: Rc<dyn Fn(&mut Window, &mut App)>,
}

/// Payload dispatched when the user presses left mouse button inside a `SelectableTextElement`.
pub struct SelectableTextMouseDown {
    pub msg_id: u64,
    pub run_index: usize,
    pub byte_offset: usize,
    pub click_count: usize,
    pub shift_held: bool,
    pub position: Point<Pixels>,
    pub pending_click: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
}

/// Per-message context threaded into `render_rich_message_body_with_selection`.
#[derive(Clone)]
pub struct RichTextSelectionContext {
    pub msg_id: u64,
    pub active_selection: Option<MessageTextSelection>,
    pub measured_runs: Rc<RefCell<HashMap<u64, Vec<MeasuredTextRun>>>>,
    pub next_run_index: Rc<Cell<usize>>,
    pub on_mouse_down: Rc<dyn Fn(SelectableTextMouseDown, &mut Window, &mut App)>,
    pub selection_bg: Hsla,
    pub no_forwards: bool,
}

impl RichTextSelectionContext {
    pub fn new(
        msg_id: u64,
        active_selection: Option<MessageTextSelection>,
        measured_runs: Rc<RefCell<HashMap<u64, Vec<MeasuredTextRun>>>>,
        selection_bg: Hsla,
        on_mouse_down: Rc<dyn Fn(SelectableTextMouseDown, &mut Window, &mut App)>,
    ) -> Self {
        Self {
            msg_id,
            active_selection,
            measured_runs,
            next_run_index: Rc::new(Cell::new(0)),
            on_mouse_down,
            selection_bg,
            no_forwards: false,
        }
    }

    pub fn with_no_forwards(mut self, no_forwards: bool) -> Self {
        self.no_forwards = no_forwards;
        self
    }

    pub fn alloc_run_index(&self) -> usize {
        let idx = self.next_run_index.get();
        self.next_run_index.set(idx + 1);
        idx
    }

    pub fn byte_range_for_run(&self, run_index: usize, text_len: usize) -> Option<Range<usize>> {
        self.active_selection
            .as_ref()
            .and_then(|sel| sel.byte_range_for_run(self.msg_id, run_index, text_len))
    }

    pub fn register_run(
        &self,
        run_index: usize,
        text: SharedString,
        prefix_sep: &'static str,
        layout: TextLayout,
    ) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        let bounds = Rc::new(Cell::new(None));
        self.measured_runs
            .borrow_mut()
            .entry(self.msg_id)
            .or_default()
            .push(MeasuredTextRun {
                run_index,
                text,
                prefix_sep,
                layout,
                bounds: bounds.clone(),
            });
        bounds
    }
}

/// Clamps `idx` down to the nearest valid UTF-8 character boundary within `text`.
pub fn floor_char_boundary(text: &str, idx: usize) -> usize {
    let mut i = idx.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Advances `idx` to the next UTF-8 character boundary in `text`.
pub fn next_char_boundary(text: &str, idx: usize) -> usize {
    let cur = floor_char_boundary(text, idx);
    if cur >= text.len() {
        return text.len();
    }
    text[cur..]
        .chars()
        .next()
        .map(|c| cur + c.len_utf8())
        .unwrap_or(text.len())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordCharClass {
    Whitespace,
    AsciiWord,
    Cjk,
    Punct,
}

fn classify_word_char(c: char) -> WordCharClass {
    if c.is_whitespace() {
        WordCharClass::Whitespace
    } else if c.is_ascii_alphanumeric() || c == '_' {
        WordCharClass::AsciiWord
    } else if matches!(
        c as u32,
        0x2E80..=0x2FFF
            | 0x3040..=0x30FF
            | 0x3400..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    ) {
        WordCharClass::Cjk
    } else if c.is_alphanumeric() {
        WordCharClass::AsciiWord
    } else {
        WordCharClass::Punct
    }
}

/// Computes the double-click word range surrounding `byte_offset` inside `text`.
pub fn word_range_at(text: &str, byte_offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let mut pos = floor_char_boundary(text, byte_offset);
    if pos >= text.len() {
        if let Some((last_idx, _)) = text.char_indices().next_back() {
            pos = last_idx;
        } else {
            return 0..0;
        }
    }
    let Some(pivot) = text[pos..].chars().next() else {
        return 0..0;
    };
    let target_class = classify_word_char(pivot);

    let mut start = pos;
    for (i, ch) in text[..pos].char_indices().rev() {
        if classify_word_char(ch) == target_class {
            start = i;
        } else {
            break;
        }
    }
    let mut end = pos + pivot.len_utf8();
    for (rel_i, ch) in text[end..].char_indices() {
        if classify_word_char(ch) == target_class {
            end = pos + pivot.len_utf8() + rel_i + ch.len_utf8();
        } else {
            break;
        }
    }
    start..end
}

/// Merges an optional selection highlight range into existing non-overlapping `StyledText`
/// highlights without violating `StyledText::with_highlights`'s sorted, disjoint invariant.
pub fn merge_selection_highlight(
    text: &str,
    base: Vec<(Range<usize>, HighlightStyle)>,
    selection: Option<Range<usize>>,
    selection_bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(raw_sel) = selection else {
        return base;
    };
    let text_len = text.len();
    let sel_s = floor_char_boundary(text, raw_sel.start.min(text_len));
    let sel_e = floor_char_boundary(text, raw_sel.end.min(text_len));
    if sel_s >= sel_e {
        return base;
    }

    let mut clean_base: Vec<(Range<usize>, HighlightStyle)> = base
        .into_iter()
        .filter_map(|(r, hs)| {
            let s = floor_char_boundary(text, r.start.min(text_len));
            let e = floor_char_boundary(text, r.end.min(text_len));
            (s < e).then_some((s..e, hs))
        })
        .collect();
    clean_base.sort_by_key(|(r, _)| (r.start, r.end));

    let mut points: Vec<usize> = Vec::with_capacity(clean_base.len() * 2 + 2);
    points.push(sel_s);
    points.push(sel_e);
    for (r, _) in &clean_base {
        points.push(r.start);
        points.push(r.end);
    }
    points.sort_unstable();
    points.dedup();

    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(points.len());
    let mut base_idx = 0usize;

    for win in points.windows(2) {
        let a = win[0];
        let b = win[1];
        if a >= b {
            continue;
        }
        while base_idx < clean_base.len() && clean_base[base_idx].0.end <= a {
            base_idx += 1;
        }
        let in_base = clean_base
            .get(base_idx)
            .filter(|(r, _)| r.start <= a && r.end >= b)
            .map(|(_, hs)| *hs);
        let in_sel = a >= sel_s && b <= sel_e;

        match (in_base, in_sel) {
            (Some(mut hs), true) => {
                hs.background_color = Some(selection_bg);
                merged.push((a..b, hs));
            }
            (Some(hs), false) => {
                merged.push((a..b, hs));
            }
            (None, true) => {
                let mut hs = HighlightStyle::default();
                hs.background_color = Some(selection_bg);
                merged.push((a..b, hs));
            }
            (None, false) => {}
        }
    }

    merged
}

/// Maps a screen-space pixel position to the closest valid UTF-8 byte boundary inside a
/// prepained `TextLayout`, snapping across glyph midpoints so the last character on any
/// line can be selected effortlessly.
pub fn closest_byte_offset_for_position(
    text: &str,
    layout: &TextLayout,
    position: Point<Pixels>,
) -> usize {
    if text.is_empty() {
        return 0;
    }
    match layout.index_for_position(position) {
        Err(idx) => floor_char_boundary(text, idx),
        Ok(idx) => {
            let start = floor_char_boundary(text, idx);
            let next = next_char_boundary(text, start);
            if next > start {
                if let (Some(p0), Some(p1)) =
                    (layout.position_for_index(start), layout.position_for_index(next))
                {
                    if (f32::from(p1.y) - f32::from(p0.y)).abs() < 1.5 {
                        let mid_x = (f32::from(p0.x) + f32::from(p1.x)) * 0.5;
                        if f32::from(position.x) > mid_x {
                            return next;
                        }
                    }
                }
            }
            start
        }
    }
}

/// Hit-tests `position` against all prepained text runs of a message, smoothly handling
/// direct hits, horizontal margins, vertical gaps between paragraphs/list items,
/// multi-column tables, and dragging above/below the message bubble.
pub fn hit_test_message_runs(
    runs: &[MeasuredTextRun],
    position: Point<Pixels>,
) -> Option<MessageTextCursor> {
    let mut active: Vec<(&MeasuredTextRun, Bounds<Pixels>)> = runs
        .iter()
        .filter_map(|r| r.bounds.get().map(|b| (r, b)))
        .collect();
    if active.is_empty() {
        return None;
    }
    active.sort_by_key(|(r, _)| r.run_index);

    // 1. Direct hit inside a run's bounding box.
    for &(run, bounds) in &active {
        if bounds.contains(&position) {
            let offset = closest_byte_offset_for_position(&run.text, &run.layout, position);
            return Some(MessageTextCursor {
                run_index: run.run_index,
                byte_offset: offset,
            });
        }
    }

    let py = f32::from(position.y);
    let px_val = f32::from(position.x);

    // 2. Runs whose vertical band covers `position.y` (horizontal margin or table row).
    let mut band_best: Option<(&MeasuredTextRun, Bounds<Pixels>, f32)> = None;
    for &(run, bounds) in &active {
        let top = f32::from(bounds.top());
        let bottom = f32::from(bounds.bottom());
        if py >= top && py <= bottom {
            let left = f32::from(bounds.left());
            let right = f32::from(bounds.right());
            let dx = if px_val < left {
                left - px_val
            } else if px_val > right {
                px_val - right
            } else {
                0.0
            };
            if band_best.is_none_or(|(_, _, best_dx)| dx < best_dx) {
                band_best = Some((run, bounds, dx));
            }
        }
    }
    if let Some((run, bounds, _)) = band_best {
        let clamped_pos = point(position.x, position.y.clamp(bounds.top(), bounds.bottom()));
        let offset = closest_byte_offset_for_position(&run.text, &run.layout, clamped_pos);
        return Some(MessageTextCursor {
            run_index: run.run_index,
            byte_offset: offset,
        });
    }

    // 3. Strictly above the topmost run -> start of first run.
    let min_top = active
        .iter()
        .map(|(_, b)| f32::from(b.top()))
        .fold(f32::INFINITY, f32::min);
    if py < min_top {
        let first = active[0].0;
        return Some(MessageTextCursor {
            run_index: first.run_index,
            byte_offset: 0,
        });
    }

    // 4. Strictly below the bottommost run -> end of last run.
    let max_bottom = active
        .iter()
        .map(|(_, b)| f32::from(b.bottom()))
        .fold(f32::NEG_INFINITY, f32::max);
    if py > max_bottom {
        let last = active[active.len() - 1].0;
        return Some(MessageTextCursor {
            run_index: last.run_index,
            byte_offset: last.text.len(),
        });
    }

    // 5. Inside a vertical gap between blocks -> project onto the vertically nearest run
    //    (breaking ties by horizontal distance) so vertical dragging feels silky smooth.
    let mut nearest: Option<(&MeasuredTextRun, Bounds<Pixels>, f32, f32)> = None;
    for &(run, bounds) in &active {
        let top = f32::from(bounds.top());
        let bottom = f32::from(bounds.bottom());
        let dy = if py < top {
            top - py
        } else if py > bottom {
            py - bottom
        } else {
            0.0
        };
        let left = f32::from(bounds.left());
        let right = f32::from(bounds.right());
        let dx = if px_val < left {
            left - px_val
        } else if px_val > right {
            px_val - right
        } else {
            0.0
        };
        let replace = match nearest {
            None => true,
            Some((_, _, best_dy, best_dx)) => {
                dy < best_dy - 0.5 || ((dy - best_dy).abs() <= 0.5 && dx < best_dx)
            }
        };
        if replace {
            nearest = Some((run, bounds, dy, dx));
        }
    }
    let (run, bounds, _, _) = nearest?;
    let clamped_y = if py < f32::from(bounds.top()) {
        bounds.top() + px(0.5)
    } else {
        (bounds.bottom() - px(0.5)).max(bounds.top())
    };
    let offset =
        closest_byte_offset_for_position(&run.text, &run.layout, point(position.x, clamped_y));
    Some(MessageTextCursor {
        run_index: run.run_index,
        byte_offset: offset,
    })
}

/// Custom GPUI text element wrapping `StyledText` with I-beam / pointer cursor feedback,
/// clickable link preservation, live layout bounds registration, and left mouse-down selection initiation.
pub struct SelectableTextElement {
    element_id: ElementId,
    text: StyledText,
    raw_text: SharedString,
    msg_id: u64,
    run_index: usize,
    bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
    clickable_ranges: Vec<Range<usize>>,
    on_click_range: Option<Rc<dyn Fn(usize, &mut Window, &mut App)>>,
    on_mouse_down: Option<Rc<dyn Fn(SelectableTextMouseDown, &mut Window, &mut App)>>,
}

impl SelectableTextElement {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        element_id: impl Into<ElementId>,
        text: StyledText,
        raw_text: SharedString,
        msg_id: u64,
        run_index: usize,
        bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
        clickable_ranges: Vec<Range<usize>>,
        on_click_range: Option<Rc<dyn Fn(usize, &mut Window, &mut App)>>,
        on_mouse_down: Rc<dyn Fn(SelectableTextMouseDown, &mut Window, &mut App)>,
    ) -> Self {
        Self {
            element_id: element_id.into(),
            text,
            raw_text,
            msg_id,
            run_index,
            bounds_cell,
            clickable_ranges,
            on_click_range,
            on_mouse_down: Some(on_mouse_down),
        }
    }
}

impl Element for SelectableTextElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.element_id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.text.request_layout(None, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.text
            .prepaint(None, inspector_id, bounds, state, window, cx);
        self.bounds_cell.set(Some(bounds));
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let text_layout = self.text.layout().clone();
        let mouse_pos = window.mouse_position();
        let hovering_clickable = !self.clickable_ranges.is_empty()
            && text_layout
                .index_for_position(mouse_pos)
                .ok()
                .is_some_and(|ix| self.clickable_ranges.iter().any(|r| r.contains(&ix)));
        window.set_cursor_style(
            if hovering_clickable {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            },
            hitbox,
        );

        if let Some(on_mouse_down) = self.on_mouse_down.take() {
            let hitbox = hitbox.clone();
            let text_layout = text_layout.clone();
            let raw_text = self.raw_text.clone();
            let msg_id = self.msg_id;
            let run_index = self.run_index;
            let clickable_ranges = self.clickable_ranges.clone();
            let on_click_range = self.on_click_range.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hitbox.is_hovered(window)
                {
                    let byte_offset =
                        closest_byte_offset_for_position(&raw_text, &text_layout, event.position);
                    let pending_click = text_layout
                        .index_for_position(event.position)
                        .ok()
                        .and_then(|ix| clickable_ranges.iter().position(|r| r.contains(&ix)))
                        .and_then(|rix| {
                            on_click_range.as_ref().map(|cb| {
                                let cb = cb.clone();
                                Rc::new(move |w: &mut Window, app: &mut App| cb(rix, w, app))
                                    as Rc<dyn Fn(&mut Window, &mut App)>
                            })
                        });
                    on_mouse_down(
                        SelectableTextMouseDown {
                            msg_id,
                            run_index,
                            byte_offset,
                            click_count: event.click_count,
                            shift_held: event.modifiers.shift,
                            position: event.position,
                            pending_click,
                        },
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }
            });
        }

        self.text
            .paint(None, inspector_id, bounds, &mut (), &mut (), window, cx);
    }
}

impl IntoElement for SelectableTextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Zero-layout window mouse observer attached to `ConversationStage` so drag-selection
/// continues smoothly across block boundaries, margins, and outside the bubble, and
/// `MouseUp` is never missed even on rapid single-frame clicks.
pub struct TextSelectionDragObserver {
    is_dragging: Rc<Cell<bool>>,
    on_mouse_move: Option<Rc<dyn Fn(&MouseMoveEvent, &mut Window, &mut App)>>,
    on_mouse_up: Option<Rc<dyn Fn(&MouseUpEvent, &mut Window, &mut App)>>,
}

impl TextSelectionDragObserver {
    pub fn new(
        is_dragging: Rc<Cell<bool>>,
        on_mouse_move: Rc<dyn Fn(&MouseMoveEvent, &mut Window, &mut App)>,
        on_mouse_up: Rc<dyn Fn(&MouseUpEvent, &mut Window, &mut App)>,
    ) -> Self {
        Self {
            is_dragging,
            on_mouse_move: Some(on_mouse_move),
            on_mouse_up: Some(on_mouse_up),
        }
    }
}

impl Element for TextSelectionDragObserver {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        style.size.width = px(0.0).into();
        style.size.height = px(0.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        if let Some(on_move) = self.on_mouse_move.take() {
            let flag = self.is_dragging.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && flag.get() {
                    on_move(event, window, cx);
                }
            });
        }
        if let Some(on_up) = self.on_mouse_up.take() {
            let flag = self.is_dragging.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && flag.get()
                {
                    on_up(event, window, cx);
                }
            });
        }
    }
}

impl IntoElement for TextSelectionDragObserver {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_runs() -> Vec<SelectableTextRunSnapshot> {
        vec![
            SelectableTextRunSnapshot {
                run_index: 0,
                text: "操作执行步骤：".to_string(),
                prefix_sep: "",
            },
            SelectableTextRunSnapshot {
                run_index: 1,
                text: "内置浏览器导航：https://mp.weixin.qq.com/".to_string(),
                prefix_sep: "\n",
            },
            SelectableTextRunSnapshot {
                run_index: 2,
                text: "自动化交互：自动定位并点击".to_string(),
                prefix_sep: "\n",
            },
        ]
    }

    #[std::prelude::v1::test]
    fn partial_selection_single_run_cjk_and_ascii_forward_and_backward() {
        let runs = sample_runs();
        let url_start = runs[1].text.find("https://").unwrap();
        let url_end = runs[1].text.len();

        let forward = MessageTextSelection {
            msg_id: 10,
            anchor: MessageTextCursor {
                run_index: 1,
                byte_offset: url_start,
            },
            head: MessageTextCursor {
                run_index: 1,
                byte_offset: url_end,
            },
            is_dragging: false,
            runs: runs.clone(),
        };
        assert_eq!(
            forward.selected_text().as_deref(),
            Some("https://mp.weixin.qq.com/")
        );
        assert_eq!(
            forward.byte_range_for_run(10, 1, runs[1].text.len()),
            Some(url_start..url_end)
        );
        assert_eq!(forward.byte_range_for_run(10, 0, runs[0].text.len()), None);
        assert_eq!(forward.byte_range_for_run(99, 1, runs[1].text.len()), None);

        // Backward drag produces the exact same extracted string
        let backward = MessageTextSelection {
            msg_id: 10,
            anchor: MessageTextCursor {
                run_index: 1,
                byte_offset: url_end,
            },
            head: MessageTextCursor {
                run_index: 1,
                byte_offset: url_start,
            },
            is_dragging: false,
            runs,
        };
        assert_eq!(backward.selected_text(), forward.selected_text());
    }

    #[std::prelude::v1::test]
    fn partial_selection_across_multiple_blocks_joins_separators() {
        let runs = sample_runs();
        let start_in_0 = "操作".len();
        let end_in_2 = "自动化交互".len();
        let sel = MessageTextSelection {
            msg_id: 42,
            anchor: MessageTextCursor {
                run_index: 0,
                byte_offset: start_in_0,
            },
            head: MessageTextCursor {
                run_index: 2,
                byte_offset: end_in_2,
            },
            is_dragging: false,
            runs: runs.clone(),
        };
        assert_eq!(
            sel.selected_text().as_deref(),
            Some("执行步骤：\n内置浏览器导航：https://mp.weixin.qq.com/\n自动化交互")
        );
        assert_eq!(
            sel.byte_range_for_run(42, 0, runs[0].text.len()),
            Some(start_in_0..runs[0].text.len())
        );
        assert_eq!(
            sel.byte_range_for_run(42, 1, runs[1].text.len()),
            Some(0..runs[1].text.len())
        );
        assert_eq!(
            sel.byte_range_for_run(42, 2, runs[2].text.len()),
            Some(0..end_in_2)
        );
    }

    #[std::prelude::v1::test]
    fn word_range_at_handles_cjk_ascii_and_boundaries() {
        let text = "已全程使用 (Fabushi) 完成!";
        let ob_pos = text.find("Fabushi").unwrap() + 2;
        assert_eq!(&text[word_range_at(text, ob_pos)], "Fabushi");

        let cjk_pos = "已全".len();
        assert_eq!(&text[word_range_at(text, cjk_pos)], "已全程使用");

        // Mid-character byte index is safely floored to valid char boundary
        let r = word_range_at(text, 1);
        assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
        assert_eq!(&text[r], "已全程使用");
    }

    #[std::prelude::v1::test]
    fn merge_selection_highlight_splits_overlapping_styles_cleanly() {
        let text = "Hello bold world!";
        let mut bold = HighlightStyle::default();
        bold.font_weight = Some(FontWeight::BOLD);
        let sel_bg = Hsla::from(rgba(0x0A84FF48));

        // Selection [3..13] overlaps bold [6..10]
        let merged = merge_selection_highlight(text, vec![(6..10, bold)], Some(3..13), sel_bg);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].0, 3..6);
        assert_eq!(merged[0].1.font_weight, None);
        assert_eq!(merged[0].1.background_color, Some(sel_bg));

        assert_eq!(merged[1].0, 6..10);
        assert_eq!(merged[1].1.font_weight, Some(FontWeight::BOLD));
        assert_eq!(merged[1].1.background_color, Some(sel_bg));

        assert_eq!(merged[2].0, 10..13);
        assert_eq!(merged[2].1.font_weight, None);
        assert_eq!(merged[2].1.background_color, Some(sel_bg));

        // Disjoint invariant check
        for pair in merged.windows(2) {
            assert!(pair[0].0.end <= pair[1].0.start);
        }
    }
}
