//! Reusable stateless GPUI chrome widgets shared across Community feed, cards, nav, and right rail.

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_proto::community_contracts::{ActorKind, VerifiedTier};

use fabushi_desktop_ui::components::avatar::{parse_fabushi_hex_color, render_fabushi_shape_avatar};
use fabushi_desktop_ui::components::grok_bot_avatar::{render_grok_persona_avatar, GrokPersonaState};
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{tg_icon, IconName, TdesktopThemePalette};
use fabushi_desktop_ui::modal_surface::macos_popover_surface;
use fabushi_desktop_ui::rich_meta::resolve_image_source;

use super::state::{BskyPostLabel, BlueskyFontScale, BlueskyThemeVariant, CommunityPopover, CommunityRoute};
use super::workspace::CommunityWorkspace;

/// Concrete resolved Bluesky `@bsky.app/alf@0.2.2` appearance mode (`BSKY-F21`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlueskyThemeMode {
    Light,
    Dim,
    Dark,
}

/// Canonical `@bsky.app/alf@0.2.2` design token palette (`Light`, `Dim` default dark, `Dark`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlueskyPalette {
    pub mode: BlueskyThemeMode,
    pub font_scale: BlueskyFontScale,
    pub bg: u32,
    pub bg_contrast_25: u32,
    pub bg_contrast_50: u32,
    pub border_contrast_low: u32,
    pub border_contrast_medium: u32,
    pub border_contrast_high: u32,
    pub text: u32,
    pub text_contrast_high: u32,
    pub text_contrast_medium: u32,
    pub text_contrast_low: u32,
    pub primary_500: u32,
    pub primary_hover: u32,
    pub text_link: u32,
    pub primary_50: u32,
    pub positive_500: u32,
    pub like_pink: u32,
    pub negative_500: u32,
    pub labeler_purple: u32,
    pub labeler_purple_dark: u32,
}

impl BlueskyPalette {
    /// Returns the exact `@bsky.app/alf@0.2.2` token table for `mode` and `font_scale`.
    pub const fn for_mode(mode: BlueskyThemeMode, font_scale: BlueskyFontScale) -> Self {
        match mode {
            BlueskyThemeMode::Light => Self {
                mode,
                font_scale,
                bg: 0xFFFFFF,
                bg_contrast_25: 0xF9FAFB,
                bg_contrast_50: 0xEFF2F6,
                border_contrast_low: 0xDCE2EA,
                border_contrast_medium: 0xC0CAD8,
                border_contrast_high: 0xA5B2C5,
                text: 0x000000,
                text_contrast_high: 0x232E3E,
                text_contrast_medium: 0x405168,
                text_contrast_low: 0x8798B0,
                primary_500: 0x006AFF,
                primary_hover: 0x0059D6,
                text_link: 0x006AFF,
                primary_50: 0xE5F0FF,
                positive_500: 0x09B35E,
                like_pink: 0xEC4899,
                negative_500: 0xE91646,
                labeler_purple: 0x6900FF,
                labeler_purple_dark: 0x5300CA,
            },
            BlueskyThemeMode::Dim => Self {
                mode,
                font_scale,
                bg: 0x151D28,
                bg_contrast_25: 0x1C2736,
                bg_contrast_50: 0x222E3F,
                border_contrast_low: 0x2C3A4E,
                border_contrast_medium: 0x394960,
                border_contrast_high: 0x485B75,
                text: 0xFFFFFF,
                text_contrast_high: 0xE2E7EE,
                text_contrast_medium: 0xABB8C9,
                text_contrast_low: 0x586C89,
                primary_500: 0x0F73FF,
                primary_hover: 0x0661E0,
                text_link: 0x4D97FF,
                primary_50: 0x122949,
                positive_500: 0x0AC266,
                like_pink: 0xEC4899,
                negative_500: 0xEB2452,
                labeler_purple: 0x6900FF,
                labeler_purple_dark: 0x5300CA,
            },
            BlueskyThemeMode::Dark => Self {
                mode,
                font_scale,
                bg: 0x000000,
                bg_contrast_25: 0x111822,
                bg_contrast_50: 0x19222E,
                border_contrast_low: 0x232E3E,
                border_contrast_medium: 0x313F54,
                border_contrast_high: 0x405168,
                text: 0xFFFFFF,
                text_contrast_high: 0xDCE2EA,
                text_contrast_medium: 0xA5B2C5,
                text_contrast_low: 0x526580,
                primary_500: 0x006AFF,
                primary_hover: 0x0059D6,
                text_link: 0x4291FF,
                primary_50: 0x001E47,
                positive_500: 0x09B35E,
                like_pink: 0xEC4899,
                negative_500: 0xE91646,
                labeler_purple: 0x6900FF,
                labeler_purple_dark: 0x5300CA,
            },
        }
    }

    /// Resolves host dark/light theme plus explicit Bluesky preference (host dark defaults to `Dim`).
    pub fn resolve(
        td_pal: &TdesktopThemePalette,
        variant: BlueskyThemeVariant,
        scale: BlueskyFontScale,
    ) -> Self {
        let mode = match variant {
            BlueskyThemeVariant::System => {
                if td_pal.mode.is_dark() {
                    BlueskyThemeMode::Dim
                } else {
                    BlueskyThemeMode::Light
                }
            }
            BlueskyThemeVariant::Light => BlueskyThemeMode::Light,
            BlueskyThemeVariant::Dim => BlueskyThemeMode::Dim,
            BlueskyThemeVariant::Dark => BlueskyThemeMode::Dark,
        };
        Self::for_mode(mode, scale)
    }

    pub fn fs(&self, base_px: f32) -> Pixels {
        px(base_px * self.font_scale.factor())
    }

    pub const fn is_dark(&self) -> bool {
        !matches!(self.mode, BlueskyThemeMode::Light)
    }

    pub const fn thread_line_color(&self) -> u32 {
        if self.is_dark() {
            self.border_contrast_medium
        } else {
            self.border_contrast_low
        }
    }

    /// Uppercase `#RRGGBB` formatting for ALF tokens.
    pub fn hex_string(rgb_val: u32) -> String {
        format!("#{:06X}", rgb_val & 0x00FF_FFFF)
    }
}

/// Audits Bluesky ALF blues vs legacy Fabushi blues via `is_legacy_blue_rgb`.
/// Returns `(alf_flagged_count, telegram_flagged_count)` -> `(0, 4)`.
pub fn alf_blues_legacy_audit() -> (usize, usize) {
    use fabushi_desktop_ui::apple_primitives::is_legacy_blue_rgb;
    let alf_blues = [0x006AFF, 0x0F73FF, 0x4291FF, 0x4D97FF, 0x1085FE];
    let telegram_blues = [0x007AFF, 0x3390EC, 0x2B5278, 0x2AABEE];
    let alf_flagged = alf_blues
        .iter()
        .copied()
        .filter(|c| is_legacy_blue_rgb(*c))
        .count();
    let telegram_flagged = telegram_blues
        .iter()
        .copied()
        .filter(|c| is_legacy_blue_rgb(*c))
        .count();
    (alf_flagged, telegram_flagged)
}

/// Normalizes any `TdesktopThemePalette` onto OpenBot `383a35d2`'s monochrome surface hierarchy
/// for `CommunityWorkspace` while preserving `pal.mode` (`Day`/`Night`/`Classic`/`Tinted`) intact.
pub fn community_openbot_palette(pal: TdesktopThemePalette) -> TdesktopThemePalette {
    let mut p = pal.with_openbot_chrome();
    if p.mode.is_dark() {
        p.stage_bg = 0x1A1A1A;
        p.dialogs_bg = 0x1A1A1A;
        p.card_bg = 0x212121;
        p.input_bg = 0x212121;
        p.modal_bg = 0x212121;
        p.menu_bg = 0x212121;
        p.service_pill_bg = 0x242424;
        p.hover_bg = 0x242424;
        p.dialogs_hover_bg = 0x242424;
        p.dialogs_active_bg = 0x2A2A2A;
        p.border_fg = 0x262626;
        p.accent = 0xF0F0F0;
        p.accent_hover = 0xDCDCDC;
        p.active_button_fg = 0x141414;
        p.unread_badge_bg = 0xF0F0F0;
        p.unread_badge_fg = 0x141414;
    } else {
        p.stage_bg = 0xF5F5F6;
        p.dialogs_bg = 0xF5F5F6;
        p.card_bg = 0xFFFFFF;
        p.input_bg = 0xFFFFFF;
        p.modal_bg = 0xFFFFFF;
        p.menu_bg = 0xFFFFFF;
        p.service_pill_bg = 0xF0F0F2;
        p.hover_bg = 0xF0F0F2;
        p.dialogs_hover_bg = 0xF0F0F2;
        p.dialogs_active_bg = 0xE8E8EB;
        p.border_fg = 0xDCDCE0;
        p.accent = 0x1C1C1E;
        p.accent_hover = 0x3A3A3C;
        p.active_button_fg = 0xFFFFFF;
        p.unread_badge_bg = 0x1C1C1E;
        p.unread_badge_fg = 0xFFFFFF;
    }
    p
}

/// Computes live OpenBot Community Hub shell geometry and monochrome token audit (`UI-F18`),
/// deriving `legacy_blue_pill_count` strictly from `community_openbot_palette(pal)`.
pub fn compute_community_hub_layout(
    pal: &TdesktopThemePalette,
    vp_w: f32,
) -> fabushi_desktop_ui::apple_primitives::ContentHubShellLayoutSnapshot {
    use fabushi_desktop_ui::apple_primitives::{
        is_legacy_blue_rgb, rgb24_to_hex, ContentHubShellLayoutSnapshot,
        OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH, OPENBOT_MARKETPLACE_LEFT_NAV_WIDTH,
        OPENBOT_PAGE_HEADER_HEIGHT,
    };
    let comm_pal = community_openbot_palette(*pal);
    let mut legacy_blue_pill_count = 0usize;
    for color in [
        comm_pal.accent,
        comm_pal.unread_badge_bg,
        comm_pal.dialogs_active_bg,
        comm_pal.card_bg,
    ] {
        if is_legacy_blue_rgb(color) {
            legacy_blue_pill_count += 1;
        }
    }
    ContentHubShellLayoutSnapshot {
        active_page: "community",
        viewport_width_px: if vp_w.is_finite() && vp_w > 0.0 { vp_w } else { 0.0 },
        page_header_height_px: OPENBOT_PAGE_HEADER_HEIGHT,
        left_nav_width_px: OPENBOT_MARKETPLACE_LEFT_NAV_WIDTH,
        content_max_width_px: OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH,
        canvas_hex: rgb24_to_hex(comm_pal.stage_bg),
        card_surface_hex: rgb24_to_hex(comm_pal.card_bg),
        hairline_hex: rgb24_to_hex(comm_pal.border_fg),
        primary_cta_bg_hex: rgb24_to_hex(comm_pal.accent),
        primary_cta_fg_hex: rgb24_to_hex(comm_pal.active_button_fg),
        legacy_blue_pill_count,
    }
}

/// Resolves a community media attachment or avatar reference into an HTTP(S)/file URL or local path.
pub fn resolve_community_media_url(
    base_url: &str,
    media_id: Option<&str>,
    explicit_url: Option<&str>,
) -> Option<String> {
    let base = base_url.trim().trim_end_matches('/');
    let is_direct_scheme = |raw: &str| {
        let lower = raw.to_ascii_lowercase();
        lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("file://")
    };
    if let Some(raw) = explicit_url.map(str::trim).filter(|s| !s.is_empty()) {
        if is_direct_scheme(raw) || std::path::Path::new(raw).exists() {
            return Some(raw.to_string());
        }
        if raw.starts_with('/') && !base.is_empty() {
            return Some(format!("{base}{raw}"));
        }
        if !base.is_empty() {
            return Some(format!("{base}/api/v1/media/stream/{}", raw.trim_start_matches('/')));
        }
        return Some(raw.to_string());
    }
    if let Some(mid) = media_id.map(str::trim).filter(|s| !s.is_empty()) {
        if is_direct_scheme(mid) || std::path::Path::new(mid).exists() {
            return Some(mid.to_string());
        }
        if !base.is_empty() {
            return Some(format!("{base}/api/v1/media/stream/{}", mid.trim_start_matches('/')));
        }
        return Some(mid.to_string());
    }
    None
}

fn match_fence_opener(bytes: &[u8], line_start: usize) -> Option<(u8, usize, usize)> {
    let len = bytes.len();
    let mut j = line_start;
    let mut spaces = 0usize;
    while j < len && bytes[j] == b' ' && spaces < 3 {
        j += 1;
        spaces += 1;
    }
    if j >= len || (bytes[j] != b'`' && bytes[j] != b'~') {
        return None;
    }
    let fch = bytes[j];
    let mut k = j;
    while k < len && bytes[k] == fch {
        k += 1;
    }
    let run = k - j;
    if run < 3 {
        return None;
    }
    let mut eol = k;
    while eol < len && bytes[eol] != b'\n' {
        eol += 1;
    }
    // CommonMark: backtick fence info strings may not contain backticks.
    if fch == b'`' && bytes[k..eol].contains(&b'`') {
        return None;
    }
    let line_end = if eol < len { eol + 1 } else { eol };
    Some((fch, run, line_end))
}

fn match_fence_closer(bytes: &[u8], line_start: usize, fch: u8, min_run: usize) -> Option<usize> {
    let len = bytes.len();
    let mut j = line_start;
    let mut spaces = 0usize;
    while j < len && bytes[j] == b' ' && spaces < 3 {
        j += 1;
        spaces += 1;
    }
    let mut k = j;
    while k < len && bytes[k] == fch {
        k += 1;
    }
    if k - j < min_run {
        return None;
    }
    let mut tail = k;
    while tail < len && matches!(bytes[tail], b' ' | b'\t' | b'\r') {
        tail += 1;
    }
    if tail == len {
        Some(tail)
    } else if bytes[tail] == b'\n' {
        Some(tail + 1)
    } else {
        None
    }
}

fn is_blank_line_at(bytes: &[u8], after_nl: usize) -> bool {
    let mut p = after_nl;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\r') {
        p += 1;
    }
    p < bytes.len() && bytes[p] == b'\n'
}

fn find_matching_backtick_run(bytes: &[u8], start: usize, run_len: usize) -> Option<usize> {
    let len = bytes.len();
    let mut p = start;
    while p < len {
        if bytes[p] == b'\n' {
            if is_blank_line_at(bytes, p + 1) || match_fence_opener(bytes, p + 1).is_some() {
                return None;
            }
            p += 1;
            continue;
        }
        if bytes[p] == b'`' {
            let mut q = p;
            while q < len && bytes[q] == b'`' {
                q += 1;
            }
            if q - p == run_len {
                return Some(q);
            }
            p = q;
        } else {
            p += 1;
        }
    }
    None
}

fn find_markdown_inline_link_end(body: &str, start: usize) -> Option<usize> {
    let bytes = body.as_bytes();
    let len = bytes.len();
    if start >= len || bytes[start] != b'[' {
        return None;
    }
    let mut p = start + 1;
    let mut bracket_depth = 1usize;
    while p < len && bracket_depth > 0 {
        let b = bytes[p];
        if b == b'\\' && p + 1 < len {
            let step = body[p + 1..].chars().next().map_or(0, char::len_utf8);
            p += 1 + step;
            continue;
        }
        if b == b'`' {
            let mut q = p;
            while q < len && bytes[q] == b'`' {
                q += 1;
            }
            if let Some(code_end) = find_matching_backtick_run(bytes, q, q - p) {
                p = code_end;
                continue;
            }
            p = q;
            continue;
        }
        if b == b'\n'
            && (is_blank_line_at(bytes, p + 1) || match_fence_opener(bytes, p + 1).is_some())
        {
            return None;
        }
        if b == b'[' {
            bracket_depth += 1;
        } else if b == b']' {
            bracket_depth -= 1;
            if bracket_depth == 0 {
                break;
            }
        }
        p += 1;
    }
    if bracket_depth != 0 || p + 1 >= len || bytes[p + 1] != b'(' {
        return None;
    }
    let mut d = p + 2;
    let mut paren_depth = 1usize;
    while d < len && paren_depth > 0 {
        let b = bytes[d];
        if b == b'\\' && d + 1 < len {
            let step = body[d + 1..].chars().next().map_or(0, char::len_utf8);
            d += 1 + step;
            continue;
        }
        if b == b'\n'
            && (is_blank_line_at(bytes, d + 1) || match_fence_opener(bytes, d + 1).is_some())
        {
            return None;
        }
        if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            paren_depth -= 1;
            if paren_depth == 0 {
                return Some(d + 1);
            }
        }
        d += 1;
    }
    None
}

fn starts_with_bare_url_scheme(s: &str) -> bool {
    let matches_ci = |pat: &str| {
        s.len() >= pat.len()
            && s.is_char_boundary(pat.len())
            && s[..pat.len()].eq_ignore_ascii_case(pat)
    };
    matches_ci("https://")
        || matches_ci("http://")
        || matches_ci("tg://")
        || matches_ci("mailto:")
}

/// Converts standalone `c/<slug>` tokens outside code fences, CommonMark inline code spans,
/// existing Markdown `[...](...)` links, and bare URLs into `[c/<slug>](tg://community/<slug>)`
/// so `render_rich_message_body` renders them clickably.
pub fn linkify_community_slugs(body: &str) -> String {
    if !body.contains("c/") {
        return body.to_string();
    }
    let bytes = body.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 32);
    let mut i = 0usize;
    let mut at_line_start = true;
    let mut active_fence: Option<(u8, usize)> = None;

    while i < len {
        // 1. Inside fenced code block: copy verbatim until matching closing fence line.
        if let Some((fch, min_run)) = active_fence {
            if at_line_start {
                if let Some(close_end) = match_fence_closer(bytes, i, fch, min_run) {
                    out.push_str(&body[i..close_end]);
                    i = close_end;
                    active_fence = None;
                    at_line_start = true;
                    continue;
                }
            }
            let mut eol = i;
            while eol < len && bytes[eol] != b'\n' {
                eol += 1;
            }
            let line_end = if eol < len { eol + 1 } else { eol };
            out.push_str(&body[i..line_end]);
            i = line_end;
            at_line_start = true;
            continue;
        }

        // 2. Line-start fenced code block opener (```+ or ~~~+).
        if at_line_start {
            if let Some((fch, run, line_end)) = match_fence_opener(bytes, i) {
                out.push_str(&body[i..line_end]);
                i = line_end;
                active_fence = Some((fch, run));
                at_line_start = true;
                continue;
            }
        }

        // 3. CommonMark inline code span matching exact N-backtick opener/closer run lengths.
        if bytes[i] == b'`' {
            let mut open_end = i;
            while open_end < len && bytes[open_end] == b'`' {
                open_end += 1;
            }
            let run_len = open_end - i;
            if let Some(close_end) = find_matching_backtick_run(bytes, open_end, run_len) {
                out.push_str(&body[i..close_end]);
                i = close_end;
            } else {
                out.push_str(&body[i..open_end]);
                i = open_end;
            }
            at_line_start = false;
            continue;
        }

        // 4. Existing Markdown inline links `[label](dest)` copied verbatim.
        if bytes[i] == b'[' {
            if let Some(link_end) = find_markdown_inline_link_end(body, i) {
                out.push_str(&body[i..link_end]);
                i = link_end;
                at_line_start = false;
                continue;
            }
        }

        // 5. Bare URLs (`http://`, `https://`, `tg://`, `mailto:`) copied verbatim.
        if starts_with_bare_url_scheme(&body[i..])
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let mut u = i;
            for ch in body[i..].chars() {
                if ch.is_whitespace() || matches!(ch, ')' | ']' | '>' | '"' | '\'') {
                    break;
                }
                u += ch.len_utf8();
            }
            out.push_str(&body[i..u]);
            i = u;
            at_line_start = false;
            continue;
        }

        // 6. Standalone `c/<slug>` matching boundary + slug length + non-path constraints.
        if bytes[i] == b'c' && i + 2 < len && bytes[i + 1] == b'/' {
            let prev_ok = match body[..i].chars().next_back() {
                None => true,
                Some(prev) => {
                    prev.is_whitespace()
                        || !prev.is_ascii()
                        || matches!(prev, '(' | ',' | ';' | '!')
                }
            };
            if prev_ok {
                let mut end = i + 2;
                while end < len
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] == b'-')
                {
                    end += 1;
                }
                let slug = &body[i + 2..end];
                let slug_len = slug.len();
                let valid_len = (fabushi_community::model::MIN_SLUG_LEN
                    ..=fabushi_community::model::MAX_SLUG_LEN)
                    .contains(&slug_len);
                let has_alnum = slug.bytes().any(|b| b.is_ascii_alphanumeric());
                let followed_by_slash = bytes.get(end) == Some(&b'/');
                if valid_len && has_alnum && !followed_by_slash {
                    out.push_str("[c/");
                    out.push_str(slug);
                    out.push_str("](tg://community/");
                    out.push_str(slug);
                    out.push(')');
                    i = end;
                    at_line_start = false;
                    continue;
                }
            }
        }

        if let Some(ch) = body[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
            at_line_start = ch == '\n';
        } else {
            break;
        }
    }
    out
}

/// Formats compact counts (`0`, `999`, `1.2K`, `3.4M`), preserving negative Reddit scores cleanly.
pub fn format_compact_count(n: i64) -> String {
    let abs = n.unsigned_abs();
    let sign = if n < 0 { "-" } else { "" };
    if abs >= 1_000_000 {
        format!("{sign}{:.1}M", abs as f64 / 1_000_000.0)
    } else if abs >= 1_000 {
        format!("{sign}{:.1}K", abs as f64 / 1_000.0)
    } else {
        format!("{n}")
    }
}

/// Formats unread badges (`0` hidden by callers, `>999` clamped to `"999+"`).
pub fn format_badge_count(count: u32) -> String {
    if count > 999 {
        "999+".to_string()
    } else {
        count.to_string()
    }
}

/// Formats Bluesky notification badges (`> 99` capped strictly to `"99+"`, matching `social-app`).
pub fn format_bsky_badge_count(count: u32) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

/// Formats an exact human-readable date & time for focal `ThreadItemAnchor` metadata & tooltips.
pub fn format_exact_timestamp(ms: i64, lang: &str) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_else(chrono::Utc::now);
    if lang.starts_with("zh") {
        dt.format("%Y年%m月%d日 %H:%M").to_string()
    } else {
        dt.format("%b %-d, %Y at %-I:%M %p").to_string()
    }
}

/// Renders the Bluesky symmetric 4-wing Butterfly vector mark using GPUI 0.2.2 `canvas` + `PathBuilder::fill`.
pub fn render_bsky_butterfly_mark(size_px: f32, color_hex: u32) -> Div {
    let sz = if size_px.is_finite() {
        size_px.clamp(12.0, 96.0)
    } else {
        28.0
    };
    let h_px = sz * (530.0 / 600.0);
    div()
        .w(px(sz))
        .h(px(h_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            canvas(
                |_bounds, _window, _cx| {},
                move |bounds, _, window, _cx| {
                    let ox = f32::from(bounds.origin.x);
                    let oy = f32::from(bounds.origin.y);
                    let sx = f32::from(bounds.size.width) / 600.0;
                    let sy = f32::from(bounds.size.height) / 530.0;
                    let pt = |x: f32, y: f32| point(px(ox + x * sx), px(oy + y * sy));
                    let mut b = PathBuilder::fill();
                    // Official Bluesky butterfly silhouette (viewBox 0 0 600 530); GPUI cubic_bezier_to(to, c1, c2).
                    b.move_to(pt(135.72, 44.03));
                    b.cubic_bezier_to(pt(300.0, 247.0), pt(202.216, 93.951), pt(273.74, 195.17));
                    b.cubic_bezier_to(pt(464.28, 44.03), pt(326.26, 195.17), pt(397.784, 93.951));
                    b.cubic_bezier_to(pt(590.0, 88.625), pt(512.26, 8.005), pt(590.0, -19.828));
                    b.cubic_bezier_to(pt(574.37, 266.22), pt(590.0, 110.225), pt(577.61, 270.07));
                    b.cubic_bezier_to(pt(409.92, 319.86), pt(563.09, 306.49), pt(484.3, 319.86));
                    b.cubic_bezier_to(pt(487.84, 496.26), pt(521.48, 338.86), pt(550.0, 443.47));
                    b.cubic_bezier_to(pt(300.0, 381.91), pt(384.62, 530.0), pt(318.21, 417.64));
                    b.cubic_bezier_to(pt(112.16, 496.26), pt(281.79, 417.64), pt(215.38, 530.0));
                    b.cubic_bezier_to(pt(190.08, 319.86), pt(50.0, 443.47), pt(78.52, 338.86));
                    b.cubic_bezier_to(pt(25.63, 266.22), pt(115.7, 319.86), pt(36.91, 306.49));
                    b.cubic_bezier_to(pt(10.0, 88.625), pt(22.39, 270.07), pt(10.0, 110.225));
                    b.cubic_bezier_to(pt(135.72, 44.03), pt(10.0, -19.828), pt(87.74, 8.005));
                    b.close();
                    if let Ok(path) = b.build() {
                        window.paint_path(path, Hsla::from(rgb(color_hex)));
                    }
                },
            )
            .size_full(),
        )
}

/// Formats relative elapsed time since `created_at_ms` in Chinese or English.
pub fn format_relative_time(created_at_ms: i64, lang: &str) -> String {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let diff_secs = ((now_ms - created_at_ms) / 1000).max(0);
    if diff_secs < 60 {
        tr_str(lang, "刚刚", "just now").to_string()
    } else if diff_secs < 3600 {
        let m = diff_secs / 60;
        if lang.starts_with("zh") {
            format!("{m}分钟前")
        } else {
            format!("{m}m")
        }
    } else if diff_secs < 86_400 {
        let h = diff_secs / 3600;
        if lang.starts_with("zh") {
            format!("{h}小时前")
        } else {
            format!("{h}h")
        }
    } else if diff_secs < 86_400 * 30 {
        let d = diff_secs / 86_400;
        if lang.starts_with("zh") {
            format!("{d}天前")
        } else {
            format!("{d}d")
        }
    } else {
        let mo = (diff_secs / (86_400 * 30)).max(1);
        if lang.starts_with("zh") {
            format!("{mo}个月前")
        } else {
            format!("{mo}mo")
        }
    }
}

/// Renders a Human or Bot first-class actor avatar without creating per-card GPUI `Entity` handles.
#[allow(clippy::too_many_arguments)]
pub fn render_actor_avatar(
    actor_id: &str,
    display_name: &str,
    kind: ActorKind,
    avatar_media_id: Option<&str>,
    avatar_shape: &str,
    avatar_color: &str,
    size_px: f32,
    surface_bg: u32,
    base_url: &str,
    paused: bool,
    pal: &TdesktopThemePalette,
) -> Div {
    let sz = size_px.max(18.0);
    if kind.is_bot_like() {
        let shape = if avatar_shape.trim().is_empty() {
            "blob"
        } else {
            avatar_shape
        };
        let color = if avatar_color.trim().is_empty() {
            let hash = fabushi_community::fnv1a_64(actor_id.as_bytes());
            TdesktopThemePalette::bot_hue_name_for_id(hash)
        } else {
            avatar_color
        };
        return render_grok_persona_avatar(
            actor_id,
            shape,
            color,
            display_name,
            sz,
            GrokPersonaState::Idle,
            surface_bg,
            paused,
        );
    }
    if let Some(url) = resolve_community_media_url(base_url, avatar_media_id, None) {
        if let Some(src) = resolve_image_source(&url, None) {
            return div()
                .w(px(sz))
                .h(px(sz))
                .flex_shrink_0()
                .rounded_full()
                .overflow_hidden()
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .child(img(src).size_full().object_fit(ObjectFit::Cover));
        }
    }
    let fallback_hash = fabushi_community::fnv1a_64(actor_id.as_bytes()) as i64;
    let hex = parse_fabushi_hex_color(avatar_color)
        .unwrap_or_else(|| pal.peer_avatar_color(fallback_hash));
    render_fabushi_shape_avatar("classic", hex, display_name, sz)
}

/// Renders compact inline citizenship & trust badges (`Verified`, `BOT`/`AI Agent`, `MOD`, `OP`).
#[allow(clippy::too_many_arguments)]
pub fn render_actor_badge_row(
    kind: ActorKind,
    verified_tier: VerifiedTier,
    bot_badge: Option<&str>,
    is_mod: bool,
    is_op: bool,
    avatar_color: &str,
    pal: &TdesktopThemePalette,
    lang: &str,
) -> Div {
    let is_dark = pal.mode.is_dark();
    let (_, bot_pill_bg, bot_pill_fg) = TdesktopThemePalette::bot_hue_colors(avatar_color, is_dark);

    div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .when(verified_tier != VerifiedTier::None, |row| {
            let icon_color = match verified_tier {
                VerifiedTier::OfficialBot => 0x8B5CF6,
                VerifiedTier::VerifiedOrg => 0xF59E0B,
                VerifiedTier::CommunityMod => 0x10B981,
                _ => pal.accent,
            };
            row.child(tg_icon(IconName::Verified, 13.0, icon_color))
        })
        .when(kind.is_bot_like(), |row| {
            let label = bot_badge
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| match kind {
                    ActorKind::HybridAgent => tr_str(lang, "AI 智能体", "AI Agent").to_string(),
                    _ => "BOT".to_string(),
                });
            row.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(5.0))
                    .bg(rgb(bot_pill_bg))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(bot_pill_fg))
                    .child(label),
            )
        })
        .when(is_mod, |row| {
            row.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(5.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.16))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0x10B981))
                    .child("MOD"),
            )
        })
        .when(is_op, |row| {
            row.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(5.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.accent))
                    .child("OP"),
            )
        })
}

/// Reddit-style horizontal `[▲ score ▼]` vote pill with active orange-red / periwinkle tinting.
pub fn render_vote_stepper_pill<V: 'static>(
    id_prefix: String,
    score: i64,
    viewer_vote: i8,
    pal: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_vote: impl Fn(&mut V, i8, &mut Context<V>) + Clone + 'static,
) -> Div {
    let up_color = if viewer_vote == 1 { 0xFF4500 } else { pal.text_secondary };
    let down_color = if viewer_vote == -1 { 0x7193FF } else { pal.text_secondary };
    let score_color = match viewer_vote {
        1 => 0xFF4500,
        -1 => 0x7193FF,
        _ => pal.text_primary,
    };
    let pill_bg = match viewer_vote {
        1 => TdesktopThemePalette::rgba_with_alpha(0xFF4500, 0.12),
        -1 => TdesktopThemePalette::rgba_with_alpha(0x7193FF, 0.14),
        _ => pal.service_pill_rgba(),
    };
    let on_up = on_vote.clone();
    let on_down = on_vote;
    let up_id = SharedString::from(format!("{id_prefix}-up"));
    let down_id = SharedString::from(format!("{id_prefix}-down"));

    div()
        .flex()
        .items_center()
        .gap(px(2.0))
        .px(px(4.0))
        .py(px(2.0))
        .rounded_full()
        .bg(pill_bg)
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .child(
            div()
                .id(up_id)
                .cursor_pointer()
                .w(px(22.0))
                .h(px(22.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(move |s| s.bg(TdesktopThemePalette::rgba_with_alpha(0xFF4500, 0.14)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_up(this, 1, cx);
                    }),
                )
                .child(tg_icon(IconName::UpvoteArrow, 14.0, up_color)),
        )
        .child(
            div()
                .px(px(3.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(score_color))
                .child(format_compact_count(score)),
        )
        .child(
            div()
                .id(down_id)
                .cursor_pointer()
                .w(px(22.0))
                .h(px(22.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(move |s| s.bg(TdesktopThemePalette::rgba_with_alpha(0x7193FF, 0.16)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_down(this, -1, cx);
                    }),
                )
                .child(tg_icon(IconName::DownvoteArrow, 14.0, down_color)),
        )
}

/// Renders a post or community flair pill chip.
pub fn render_flair_chip(text: &str, accent_hex: Option<&str>, pal: &TdesktopThemePalette) -> Div {
    let hex = accent_hex
        .and_then(parse_fabushi_hex_color)
        .unwrap_or(pal.accent);
    div()
        .px(px(7.0))
        .py(px(2.0))
        .rounded_full()
        .bg(TdesktopThemePalette::rgba_with_alpha(hex, 0.14))
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(hex, 0.28))
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(hex))
        .child(text.to_string())
}

/// Renders an NSFW or Spoiler click-to-reveal veil covering sensitive post body/media.
pub fn render_spoiler_veil<V: 'static>(
    id: SharedString,
    is_nsfw: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<V>,
    on_reveal: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let label = if is_nsfw {
        tr_str(lang, "NSFW 敏感内容 · 点击查看", "NSFW Content · Click to reveal")
    } else {
        tr_str(lang, "剧透折叠 · 点击展开内容", "Spoiler · Click to reveal")
    };
    let badge_col = if is_nsfw { pal.danger } else { pal.accent };
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .py(px(18.0))
        .px(px(14.0))
        .rounded(px(10.0))
        .bg(pal.service_pill_rgba())
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(badge_col, 0.35))
        .hover(move |s| s.bg(TdesktopThemePalette::rgba_with_alpha(badge_col, 0.12)))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_reveal(this, cx);
            }),
        )
        .child(
            div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(badge_col))
                .text_size(px(10.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(if is_nsfw { 0xFFFFFF } else { pal.active_button_fg }))
                .child(if is_nsfw { "18+" } else { "SPOILER" }),
        )
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(pal.text_secondary))
                .child(label),
        )
}

/// Renders lightweight shimmer-style placeholder cards while loading feed items.
pub fn render_loading_skeleton(count: usize, pal: &TdesktopThemePalette) -> Div {
    let bar = if pal.mode.is_dark() {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08)
    } else {
        TdesktopThemePalette::rgba_with_alpha(0x000000, 0.07)
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .children((0..count).map(move |_| {
            div()
                .w_full()
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(div().w(px(34.0)).h(px(34.0)).rounded_full().bg(bar))
                        .child(div().w(px(140.0)).h(px(12.0)).rounded(px(6.0)).bg(bar)),
                )
                .child(div().w_full().h(px(14.0)).rounded(px(6.0)).bg(bar))
                .child(div().w(px(240.0)).h(px(12.0)).rounded(px(6.0)).bg(bar))
        }))
}

/// Renders a clean centered empty state panel.
pub fn render_empty_state(
    icon: IconName,
    title: &str,
    subtitle: &str,
    pal: &TdesktopThemePalette,
) -> Div {
    div()
        .w_full()
        .py(px(42.0))
        .px(px(20.0))
        .rounded(px(14.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(tg_icon(icon, 28.0, pal.text_secondary))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(rgb(pal.text_secondary))
                .child(subtitle.to_string()),
        )
}

/// Renders committed text + underlined IME composition preedit + blinking caret inside custom GPUI text fields.
pub fn render_input_display(
    text: &str,
    preedit: Option<&str>,
    placeholder: &str,
    is_focused: bool,
    pal: &TdesktopThemePalette,
) -> Div {
    div()
        .w_full()
        .min_w(px(0.0))
        .child(fabushi_desktop_ui::components::ui::render_unified_multiline_input(
            text,
            preedit,
            placeholder,
            is_focused,
            false,
            13.0,
            fabushi_desktop_ui::components::ui::ImeAnchorKey::CommunityInput,
            pal,
        ))
}

/// Visual shape & semantics for Bluesky avatars (circular users/bots vs rounded-square labelers/feeds/lists).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BskyAvatarKind {
    User,
    Labeler,
    Algo,
    List,
    StarterPack,
}

impl BskyAvatarKind {
    pub const fn corner_radius_px(self, size_px: f32) -> f32 {
        match self {
            Self::User => size_px * 0.5,
            Self::Labeler if size_px >= 80.0 => 12.0,
            Self::Labeler | Self::Algo | Self::List | Self::StarterPack => {
                if size_px > 32.0 {
                    8.0
                } else {
                    4.0
                }
            }
        }
    }
}

/// Renders a Bluesky `UserAvatar` (circular for Humans/Bots with Grok/PlushBot persona, rounded-square
/// for Labelers/Feeds/Lists, optional `#E91646` live ring and moderation blur veil).
#[allow(clippy::too_many_arguments)]
pub fn render_bsky_user_avatar(
    actor_id: &str,
    display_name: &str,
    actor_kind: ActorKind,
    avatar_kind: BskyAvatarKind,
    avatar_media_id: Option<&str>,
    avatar_shape: &str,
    avatar_color: &str,
    size_px: f32,
    is_live: bool,
    is_blurred: bool,
    base_url: &str,
    bsky: &BlueskyPalette,
    pal: &TdesktopThemePalette,
) -> Div {
    let sz = size_px.clamp(16.0, 128.0);
    let radius = avatar_kind.corner_radius_px(sz);
    let inner = match avatar_kind {
        BskyAvatarKind::User => render_actor_avatar(
            actor_id,
            display_name,
            actor_kind,
            avatar_media_id,
            avatar_shape,
            avatar_color,
            sz,
            bsky.bg,
            base_url,
            true,
            pal,
        ),
        BskyAvatarKind::Labeler
        | BskyAvatarKind::Algo
        | BskyAvatarKind::List
        | BskyAvatarKind::StarterPack => {
            let (bg_hex, icon) = match avatar_kind {
                BskyAvatarKind::Labeler => (bsky.labeler_purple, IconName::ShieldMod),
                BskyAvatarKind::Algo => (bsky.primary_500, IconName::SparkleAlgo),
                BskyAvatarKind::List => (bsky.primary_500, IconName::FileDoc),
                BskyAvatarKind::StarterPack => (0x1085FE, IconName::WorkflowLayoutGrid),
                BskyAvatarKind::User => (bsky.primary_500, IconName::ContactsUsers),
            };
            div()
                .w(px(sz))
                .h(px(sz))
                .rounded(px(radius))
                .bg(rgb(bg_hex))
                .flex()
                .items_center()
                .justify_center()
                .child(tg_icon(icon, (sz * 0.54).clamp(11.0, 36.0), 0xFFFFFF))
        }
    };

    let mut frame = div()
        .relative()
        .w(px(if is_live { sz + 6.0 } else { sz }))
        .h(px(if is_live { sz + 6.0 } else { sz }))
        .flex_shrink_0()
        .rounded(px(if is_live { radius + 3.0 } else { radius }))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .when(is_live, |el| {
            el.p(px(2.0))
                .border_2()
                .border_color(rgb(bsky.negative_500))
        })
        .child(inner);

    if is_blurred {
        frame = frame.child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(radius))
                .bg(TdesktopThemePalette::rgba_with_alpha(bsky.bg_contrast_50, 0.88))
                .flex()
                .items_center()
                .justify_center()
                .child(tg_icon(IconName::ShieldMod, (sz * 0.42).clamp(10.0, 24.0), bsky.text_contrast_medium)),
        );
    }
    frame
}

/// Renders Bluesky inline profile badges: Verified/Verifier check, official `BotBadge` + AI Bot model/role pill,
/// and `⚠Invalid Handle` chip when handle fails ATProto bidirectional verification.
#[allow(clippy::too_many_arguments)]
pub fn render_bsky_profile_badges(
    actor_id: &str,
    handle: &str,
    actor_kind: ActorKind,
    verified_tier: VerifiedTier,
    is_verifier: bool,
    has_bot_label: bool,
    bot_badge: Option<&str>,
    bot_model: Option<&str>,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let is_bot = actor_kind.is_bot_like() || has_bot_label;
    let is_invalid_handle = handle.eq_ignore_ascii_case("handle.invalid");
    let bot_aid = actor_id.to_string();
    let bot_pill_text = bot_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| bot_badge.map(str::trim).filter(|s| !s.is_empty()))
        .map(ToString::to_string);

    div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .when(verified_tier != VerifiedTier::None || is_verifier, |row| {
            let check_hex = if is_verifier {
                bsky.labeler_purple
            } else {
                bsky.primary_500
            };
            row.child(tg_icon(IconName::Verified, 14.0, check_hex))
        })
        .when(is_bot, |row| {
            let badge_id = SharedString::from(format!("bsky-bot-badge-{bot_aid}"));
            row.child(
                div()
                    .id(badge_id)
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(1.5))
                    .rounded(px(5.0))
                    .bg(rgb(bsky.primary_50))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(bsky.primary_500, 0.30))
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.toggle_popover(CommunityPopover::BotBadgeInfo(bot_aid.clone()), cx);
                        }),
                    )
                    .child(tg_icon(IconName::BotRobot, 11.0, bsky.primary_500))
                    .child(
                        div()
                            .text_size(bsky.fs(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(bsky.primary_500))
                            .child(match actor_kind {
                                ActorKind::HybridAgent => tr_str(lang, "AI 智能体", "AI Bot"),
                                _ => "BOT",
                            }),
                    ),
            )
            .when_some(bot_pill_text, |r, model| {
                r.child(
                    div()
                        .px(px(5.0))
                        .py(px(1.5))
                        .rounded(px(5.0))
                        .bg(rgb(bsky.bg_contrast_50))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .text_size(bsky.fs(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(model),
                )
            })
        })
        .when(is_invalid_handle, |row| {
            row.child(
                div()
                    .px(px(5.0))
                    .py(px(1.5))
                    .rounded(px(5.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.12))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.40))
                    .text_size(bsky.fs(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.negative_500))
                    .child("⚠Invalid Handle"),
            )
        })
}

/// Evaluation result for Bluesky/Ozone `ContentHider` moderation shields (`BSKY-F23`, `BSKY-F29`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyContentHiderDecision {
    pub hidden: bool,
    pub no_override: bool,
    pub label_val: String,
    pub label_display: String,
    pub labeler_name: String,
    pub revealed: bool,
}

fn bsky_label_display_name(val: &str) -> String {
    match val.to_ascii_lowercase().as_str() {
        "porn" => "Adult Content".to_string(),
        "sexual" => "Sexually Suggestive".to_string(),
        "nudity" => "Non-sexual Nudity".to_string(),
        "graphic-media" => "Graphic Media".to_string(),
        "!hide" => "Content Hidden".to_string(),
        "!warn" => "Content Warning".to_string(),
        "!takedown" => "Takedown".to_string(),
        "!suspend" => "Account Suspended".to_string(),
        _ => val.to_string(),
    }
}

/// Returns `true` when an ATProto/Ozone label unconditionally forbids user reveal overrides.
pub fn is_bsky_force_no_override_label(lbl: &BskyPostLabel) -> bool {
    let val = lbl.val.trim();
    lbl.no_override
        || val.eq_ignore_ascii_case("!takedown")
        || val.eq_ignore_ascii_case("!suspend")
        || val.eq_ignore_ascii_case("!hide")
}

/// Evaluates all active ATProto/Ozone labels against viewer label preferences and reveal toggles,
/// selecting the highest-severity decision (`!takedown`/`!suspend` > `!hide`/`no_override` > `hide` > `warn`)
/// so ordering or `"ignore"`/`"show"` preferences can never bypass forced moderation takedowns.
pub fn evaluate_bsky_content_hider(
    labels: &[BskyPostLabel],
    viewer_prefs: &std::collections::HashMap<String, String>,
    is_revealed: bool,
) -> Option<BskyContentHiderDecision> {
    let mut best: Option<(u8, BskyContentHiderDecision)> = None;

    for lbl in labels {
        let val = lbl.val.trim();
        if val.is_empty()
            || val.eq_ignore_ascii_case("bot")
            || val.eq_ignore_ascii_case("!no-unauthenticated")
        {
            continue;
        }
        let is_force_no_override = is_bsky_force_no_override_label(lbl);
        let lower_val = val.to_ascii_lowercase();
        let pref = viewer_prefs
            .get(val)
            .or_else(|| viewer_prefs.get(&lower_val))
            .map(String::as_str)
            .unwrap_or(if is_force_no_override || val.starts_with('!') {
                "hide"
            } else {
                "warn"
            });

        if !is_force_no_override
            && (pref.eq_ignore_ascii_case("ignore") || pref.eq_ignore_ascii_case("show"))
        {
            continue;
        }

        let severity: u8 = if val.eq_ignore_ascii_case("!takedown")
            || val.eq_ignore_ascii_case("!suspend")
        {
            4
        } else if is_force_no_override {
            3
        } else if pref.eq_ignore_ascii_case("hide") {
            2
        } else {
            1
        };

        let no_override = is_force_no_override;
        let revealed = !no_override && is_revealed;
        let hidden = !revealed;
        let labeler_name = if lbl.is_self_label {
            "the author".to_string()
        } else if lbl.labeler_name.trim().is_empty() {
            "Moderation Service".to_string()
        } else {
            lbl.labeler_name.clone()
        };
        let decision = BskyContentHiderDecision {
            hidden,
            no_override,
            label_val: val.to_string(),
            label_display: bsky_label_display_name(val),
            labeler_name,
            revealed,
        };
        if best.as_ref().is_none_or(|(best_sev, _)| severity > *best_sev) {
            best = Some((severity, decision));
        }
    }

    best.map(|(_, dec)| dec)
}

/// Renders the Bluesky/Ozone `ContentHider` banner. When `no_override == true`, omits the `"Show"`
/// toggle and clicking opens `CommunityPopover::ModerationDetails`.
pub fn render_content_hider(
    post_id: &str,
    decision: &BskyContentHiderDecision,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pid_toggle = post_id.to_string();
    let pid_details = post_id.to_string();
    let lbl_val = decision.label_val.clone();
    let lbl_src = decision.labeler_name.clone();
    let no_override = decision.no_override;
    let revealed = decision.revealed;
    let subtitle = if lang.starts_with("zh") {
        format!("由 {} 标记 · 了解详情", decision.labeler_name)
    } else {
        format!("Labeled by {}. Learn more.", decision.labeler_name)
    };

    div().w_full().child(
        div()
            .id(SharedString::from(format!("bsky-content-hider-{post_id}")))
            .cursor_pointer()
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
        .rounded(px(10.0))
        .bg(rgb(bsky.bg_contrast_25))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.card_child_click_consumed = true;
                this.toggle_popover(
                    CommunityPopover::ModerationDetails {
                        post_id: pid_details.clone(),
                        label_val: lbl_val.clone(),
                        labeler: lbl_src.clone(),
                    },
                    cx,
                );
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(tg_icon(IconName::ShieldMod, 16.0, bsky.labeler_purple))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_size(bsky.fs(13.1))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.text_contrast_high))
                                .child(decision.label_display.clone()),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(11.3))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(subtitle),
                        ),
                ),
        )
        .when(!no_override, |row| {
            row.child(
                div()
                    .id(SharedString::from(format!("bsky-hider-toggle-{post_id}")))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(rgb(bsky.bg_contrast_50))
                    .hover({
                        let hbg = rgb(bsky.border_contrast_low);
                        move |s| s.bg(hbg)
                    })
                    .text_size(bsky.fs(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.text_contrast_high))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.card_child_click_consumed = true;
                            this.state.toggle_bsky_content_hider_reveal(&pid_toggle);
                            cx.notify();
                        }),
                    )
                    .child(if revealed {
                        tr_str(lang, "隐藏", "Hide")
                    } else {
                        tr_str(lang, "显示", "Show")
                    }),
            )
        }),
    )
}

/// Renders compact Bluesky informational `PostAlerts` pills (non-hiding labels & hidden-reply badges).
pub fn render_post_alerts(
    labels: &[BskyPostLabel],
    is_hidden_reply: bool,
    bsky: &BlueskyPalette,
    lang: &str,
) -> Div {
    let info_labels: Vec<String> = labels
        .iter()
        .filter(|l| !l.val.is_empty() && l.val != "bot" && l.val != "!no-unauthenticated")
        .map(|l| bsky_label_display_name(&l.val))
        .collect();
    div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(5.0))
        .children(info_labels.into_iter().map(|lbl| {
            div()
                .px(px(7.0))
                .py(px(2.0))
                .rounded_full()
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(tg_icon(IconName::ShieldMod, 11.0, bsky.labeler_purple))
                .child(
                    div()
                        .text_size(bsky.fs(11.3))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(lbl),
                )
        }))
        .when(is_hidden_reply, |row| {
            row.child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(rgb(bsky.bg_contrast_25))
                    .border_1()
                    .border_color(rgb(bsky.border_contrast_low))
                    .text_size(bsky.fs(11.3))
                    .text_color(rgb(bsky.text_contrast_medium))
                    .child(tr_str(lang, "回复已被作者隐藏", "Reply hidden")),
            )
        })
}

/// Renders the Bluesky `ProfileCard` `SwitchMenuItems` popover: 1-click Human <-> Owned AI Bot
/// identity switching, profile / Bot Studio shortcuts, and Light / Dim / Dark ALF theme selector.
pub fn render_identity_switcher_popover(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let active_id = ws.state.active_actor_id.clone();
    let active_handle = ws
        .state
        .active_actor()
        .map(|a| a.handle.clone())
        .unwrap_or_default();
    let base_url = ws.media_base_url.clone();
    let (human_actor, bot_actors) = match ws.state.identities.as_ref() {
        Some(ids) => (ids.human_actor.clone(), ids.bot_actors.clone()),
        None => (None, Vec::new()),
    };
    let hover_bg = rgb(bsky.bg_contrast_25);

    let mut card = macos_popover_surface("community-identity-popover", pal)
        .w(px(304.0))
        .p(px(10.0))
        .rounded(px(12.0))
        .bg(rgb(bsky.bg))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(6.0))
                .pb(px(6.0))
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(bsky.fs(13.1))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(tr_str(lang, "切换账户与 AI Bot (Act As)", "Switch Account (Human & Bots)")),
                ),
        );

    let mut actors = Vec::new();
    if let Some(h) = human_actor {
        actors.push(h);
    }
    actors.extend(bot_actors.iter().cloned());

    for actor in actors {
        let is_selected = actor.actor_id == active_id;
        let aid = actor.actor_id.clone();
        let row_id = SharedString::from(format!("identity-switch-{}", actor.actor_id));
        card = card.child(
            div()
                .id(row_id)
                .cursor_pointer()
                .w_full()
                .px(px(8.0))
                .py(px(7.0))
                .rounded(px(9.0))
                .when(is_selected, |el| el.bg(rgb(bsky.primary_50)))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .gap(px(9.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.switch_active_actor(aid.clone(), cx);
                    }),
                )
                .child(render_bsky_user_avatar(
                    &actor.actor_id,
                    &actor.display_name,
                    actor.actor_kind,
                    BskyAvatarKind::User,
                    actor.avatar_media_id.as_deref(),
                    &actor.avatar_shape,
                    &actor.avatar_color,
                    28.0,
                    false,
                    false,
                    &base_url,
                    &bsky,
                    &pal,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(bsky.fs(13.1))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(actor.display_name.clone()),
                                )
                                .child(render_bsky_profile_badges(
                                    &actor.actor_id,
                                    &actor.handle,
                                    actor.actor_kind,
                                    actor.verified_tier,
                                    false,
                                    actor.actor_kind.is_bot_like(),
                                    actor.bot_badge.as_deref(),
                                    actor.bot_model.as_deref(),
                                    &bsky,
                                    lang,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(11.3))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!("@{}", actor.handle)),
                        ),
                )
                .when(is_selected, |el| {
                    el.child(tg_icon(IconName::SelectCheck, 14.0, bsky.primary_500))
                }),
        );
    }

    // Quick profile + Bot Studio links
    card = card.child(
        div()
            .pt(px(4.0))
            .border_t_1()
            .border_color(rgb(bsky.border_contrast_low))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .id("identity-go-profile-btn")
                    .cursor_pointer()
                    .flex_1()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(rgb(bsky.bg_contrast_25))
                    .hover(move |s| s.bg(rgb(bsky.bg_contrast_50)))
                    .text_center()
                    .text_size(bsky.fs(11.3))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(bsky.text_contrast_high))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            if !active_handle.is_empty() {
                                this.open_actor_profile(active_handle.clone(), cx);
                            }
                        }),
                    )
                    .child(tr_str(lang, "前往主页", "Go to profile")),
            )
            .child(
                div()
                    .id("identity-open-bot-studio-btn")
                    .cursor_pointer()
                    .flex_1()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(rgb(bsky.primary_50))
                    .hover(move |s| s.bg(rgb(bsky.bg_contrast_50)))
                    .text_center()
                    .text_size(bsky.fs(11.3))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(bsky.primary_500))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.active_popover = None;
                            this.navigate_to(CommunityRoute::BotStudio, cx);
                        }),
                    )
                    .child(tr_str(lang, "Bot 工作室", "Bot Studio")),
            ),
    );

    // Bluesky Light / Dim / Dark quick theme switcher
    let theme_opts = [
        (BlueskyThemeVariant::Light, "light", tr_str(lang, "浅色", "Light")),
        (BlueskyThemeVariant::Dim, "dim", tr_str(lang, "暗蓝 Dim", "Dim")),
        (BlueskyThemeVariant::Dark, "dark", tr_str(lang, "纯黑 Dark", "Dark")),
    ];
    let cur_mode = bsky.mode;
    card = card.child(
        div()
            .pt(px(4.0))
            .border_t_1()
            .border_color(rgb(bsky.border_contrast_low))
            .flex()
            .items_center()
            .gap(px(4.0))
            .children(theme_opts.into_iter().map(|(variant, id_sfx, label)| {
                let active = matches!(
                    (variant, cur_mode),
                    (BlueskyThemeVariant::Light, BlueskyThemeMode::Light)
                        | (BlueskyThemeVariant::Dim, BlueskyThemeMode::Dim)
                        | (BlueskyThemeVariant::Dark, BlueskyThemeMode::Dark)
                );
                div()
                    .id(SharedString::from(format!("bsky-theme-switch-{id_sfx}")))
                    .cursor_pointer()
                    .flex_1()
                    .py(px(4.0))
                    .rounded_full()
                    .bg(if active { rgb(bsky.primary_500) } else { rgb(bsky.bg_contrast_25) })
                    .text_center()
                    .text_size(bsky.fs(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if active { 0xFFFFFF } else { bsky.text_contrast_medium }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_bsky_theme_variant(variant, cx);
                        }),
                    )
                    .child(label)
            })),
    );

    card.into_any_element()
}
