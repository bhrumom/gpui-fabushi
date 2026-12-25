//! OpenBot-aligned post-update "What's New" modal state, async loader, and GPUI overlay renderer.
//!
//! Matches `nightly-labs/openbot`:
//! - `packages/ui/src/features/updates/WhatsNewDialog.tsx`
//! - `packages/ui/src/features/updates/whats-new.css`
//! - `src/renderer/src/features/updates/WhatsNewOverlay.tsx`
//! - `src/renderer/src/features/updates/whats-new-context.tsx`

use std::path::Path;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::app::updater::{CURRENT_APP_VERSION, UpdaterNetworkOptions, normalize_version_string};
use crate::app::whats_new::{
    DEFAULT_CHANGELOG_URL, OPEN_FIX_LIMIT, PendingUpdateHandoff, WhatsNewGroupType, WhatsNewNotes,
    WhatsNewRelease, WhatsNewStartupDecision, claim_whats_new_version, evaluate_whats_new_startup,
    format_whats_new_version_line, load_whats_new_releases_with_options, split_whats_new_entry,
    summarize_whats_new,
};
use crate::theme::assets::{IconName, tg_icon_rgba};
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::shell::AppShell;

/// Ephemeral UI state for the post-update What's New dialog hosted on [`AppShell`].
#[derive(Debug, Clone)]
pub struct ShellWhatsNewState {
    pub open: bool,
    pub version: String,
    pub previous_version: Option<String>,
    pub notes: WhatsNewNotes,
    pub fixes_expanded: bool,
    pub request_gen: u64,
    pub auto_started: bool,
    pub pending_auto_trigger: bool,
    pub loaded_is_chinese: Option<bool>,
    pub loaded_automatic: bool,
    pub handoff_fallback: Option<PendingUpdateHandoff>,
}

impl Default for ShellWhatsNewState {
    fn default() -> Self {
        Self {
            open: false,
            version: normalize_version_string(CURRENT_APP_VERSION),
            previous_version: None,
            notes: WhatsNewNotes::Loading,
            fixes_expanded: false,
            request_gen: 0,
            auto_started: false,
            pending_auto_trigger: false,
            loaded_is_chinese: None,
            loaded_automatic: false,
            handoff_fallback: None,
        }
    }
}

impl ShellWhatsNewState {
    /// Evaluates persisted version history in `preferences_dir` to decide whether this launch
    /// should automatically show What's New once the workspace is ready.
    pub fn new_for_startup(preferences_dir: &Path, current_version: &str) -> Self {
        let mut state = Self {
            version: normalize_version_string(current_version),
            ..Self::default()
        };
        match evaluate_whats_new_startup(preferences_dir, current_version) {
            WhatsNewStartupDecision::FirstInstallClaimed | WhatsNewStartupDecision::AlreadySeen => {
                state.pending_auto_trigger = false;
            }
            WhatsNewStartupDecision::ShowAfterUpdate {
                current_version,
                previous_version,
                handoff_fallback,
            } => {
                state.version = current_version;
                state.previous_version = previous_version;
                state.handoff_fallback = handoff_fallback;
                state.pending_auto_trigger = true;
            }
        }
        state
    }
}

fn with_alpha(mut color: Rgba, alpha: f32) -> Rgba {
    color.a = alpha;
    color
}

fn stroke_lucide_poly(
    window: &mut Window,
    origin: Point<Pixels>,
    scale: f32,
    stroke_px: f32,
    pts: &[(f32, f32)],
    color: Rgba,
) {
    if pts.len() < 2 {
        return;
    }
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let mut b = PathBuilder::stroke(px(stroke_px));
    for (idx, (x, y)) in pts.iter().enumerate() {
        let p = point(px(ox + x * scale), px(oy + y * scale));
        if idx == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

/// Crisp Lucide `TriangleAlert` stroke icon (24×24 viewBox).
fn render_triangle_alert_icon(size_px: f32, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 24.0;
            let stroke = (1.8 * scale).clamp(1.2, 2.4);
            stroke_lucide_poly(
                window,
                bounds.origin,
                scale,
                stroke,
                &[(12.0, 3.2), (21.4, 19.6), (2.6, 19.6), (12.0, 3.2)],
                color,
            );
            stroke_lucide_poly(
                window,
                bounds.origin,
                scale,
                stroke,
                &[(12.0, 9.2), (12.0, 13.6)],
                color,
            );
            stroke_lucide_poly(
                window,
                bounds.origin,
                scale,
                stroke * 1.1,
                &[(12.0, 16.6), (12.0, 17.2)],
                color,
            );
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_shrink_0()
}

/// Crisp Lucide `ExternalLink` stroke icon (24×24 viewBox).
fn render_external_link_icon(size_px: f32, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 24.0;
            let stroke = (1.8 * scale).clamp(1.1, 2.2);
            stroke_lucide_poly(
                window,
                bounds.origin,
                scale,
                stroke,
                &[(15.0, 3.0), (21.0, 3.0), (21.0, 9.0)],
                color,
            );
            stroke_lucide_poly(
                window,
                bounds.origin,
                scale,
                stroke,
                &[(10.0, 14.0), (21.0, 3.0)],
                color,
            );
            stroke_lucide_poly(
                window,
                bounds.origin,
                scale,
                stroke,
                &[
                    (18.0, 13.0),
                    (18.0, 19.5),
                    (4.5, 19.5),
                    (4.5, 6.0),
                    (11.0, 6.0),
                ],
                color,
            );
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_shrink_0()
}

/// Crisp Lucide `ChevronDown` / `ChevronUp` stroke icon (24×24 viewBox).
fn render_chevron_icon(size_px: f32, expanded: bool, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 24.0;
            let stroke = (1.8 * scale).clamp(1.1, 2.2);
            let pts: &[(f32, f32)] = if expanded {
                &[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]
            } else {
                &[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]
            };
            stroke_lucide_poly(window, bounds.origin, scale, stroke, pts, color);
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_shrink_0()
}

fn render_whats_new_item(
    text: &str,
    dash_color: Rgba,
    text_pri: Rgba,
    text_muted: Rgba,
) -> AnyElement {
    let entry = split_whats_new_entry(text);
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(12.0))
        .child(
            div()
                .mt(px(9.5))
                .w(px(8.0))
                .h(px(1.5))
                .rounded_full()
                .flex_shrink_0()
                .bg(dash_color),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .line_height(relative(1.45))
                        .text_color(text_pri)
                        .child(entry.headline),
                )
                .when(!entry.detail.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.5))
                            .line_height(relative(1.45))
                            .text_color(text_muted)
                            .child(entry.detail),
                    )
                }),
        )
        .into_any_element()
}

impl AppShell {
    /// Starts the automatic post-update What's New load once the workspace is ready.
    pub(crate) fn maybe_start_auto_whats_new(&mut self, cx: &mut Context<Self>) {
        if self.overlays.whats_new.auto_started || !self.overlays.whats_new.pending_auto_trigger {
            return;
        }
        let version = self.overlays.whats_new.version.clone();
        if version.is_empty() {
            return;
        }
        let previous = self.overlays.whats_new.previous_version.clone();
        self.overlays.whats_new.auto_started = true;
        self.overlays.whats_new.pending_auto_trigger = false;
        self.load_whats_new_notes(true, version, previous, cx);
    }

    /// Manually opens the What's New dialog for the current version (Help menu / Settings entry).
    pub fn open_whats_new_dialog(&mut self, cx: &mut Context<Self>) {
        let version = if self.overlays.whats_new.version.is_empty() {
            normalize_version_string(CURRENT_APP_VERSION)
        } else {
            self.overlays.whats_new.version.clone()
        };
        if version.is_empty() {
            return;
        }
        let wn_dir = self.whats_new_storage_dir();
        let _ = claim_whats_new_version(&wn_dir, &version);
        self.overlays.whats_new.auto_started = true;
        self.overlays.whats_new.pending_auto_trigger = false;
        self.overlays.whats_new.fixes_expanded = false;
        self.load_whats_new_notes(false, version, None, cx);
    }

    /// Retries loading release notes after a network failure.
    pub fn retry_whats_new_dialog(&mut self, cx: &mut Context<Self>) {
        let version = self.overlays.whats_new.version.clone();
        let previous = self.overlays.whats_new.previous_version.clone();
        if version.is_empty() {
            return;
        }
        self.load_whats_new_notes(false, version, previous, cx);
    }

    /// Dismisses the What's New dialog and cancels any in-flight load.
    pub fn close_whats_new_dialog(&mut self, cx: &mut Context<Self>) {
        self.overlays.whats_new.request_gen = self.overlays.whats_new.request_gen.wrapping_add(1);
        self.overlays.whats_new.open = false;
        self.overlays.whats_new.fixes_expanded = false;
        cx.notify();
    }

    /// Re-fetches localized release notes if the user toggles Chinese/English while the modal is open.
    pub(crate) fn refresh_whats_new_for_locale_change(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.theme_state.is_chinese_locale;
        if !self.overlays.whats_new.open || self.overlays.whats_new.loaded_is_chinese == Some(is_zh)
        {
            return;
        }
        let version = self.overlays.whats_new.version.clone();
        let previous = self.overlays.whats_new.previous_version.clone();
        if !version.is_empty() {
            self.load_whats_new_notes(false, version, previous, cx);
        }
    }

    /// Opens the full GitHub Releases changelog in the user's system browser.
    pub fn open_whats_new_changelog(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.theme_state.is_chinese_locale;
        if let Err(err) = open_external_url_in_system_browser(DEFAULT_CHANGELOG_URL) {
            let msg = if is_zh {
                format!("Fabushi 无法打开更新日志：{err}")
            } else {
                format!("Fabushi could not open the changelog: {err}")
            };
            self.show_non_chat_toast(msg, 3000, cx);
        }
    }

    fn load_whats_new_notes(
        &mut self,
        automatic: bool,
        version: String,
        previous: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.overlays.whats_new.request_gen = self.overlays.whats_new.request_gen.wrapping_add(1);
        let req_id = self.overlays.whats_new.request_gen;
        let is_zh = self.theme_state.is_chinese_locale;
        self.overlays.whats_new.version = version.clone();
        self.overlays.whats_new.previous_version = previous.clone();
        self.overlays.whats_new.notes = WhatsNewNotes::Loading;
        self.overlays.whats_new.fixes_expanded = false;
        self.overlays.whats_new.loaded_is_chinese = Some(is_zh);
        self.overlays.whats_new.loaded_automatic = automatic;
        if !automatic {
            self.overlays.whats_new.open = true;
            cx.notify();
        }

        let handoff_fallback = self.overlays.whats_new.handoff_fallback.clone();
        let net_opts = UpdaterNetworkOptions {
            proxy: self.client.config.proxy.clone(),
            server_url: None,
            ..Default::default()
        };
        let runtime = self.client.runtime().clone();

        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                let version_task = version.clone();
                let previous_task = previous.clone();
                let res = runtime
                    .spawn(async move {
                        load_whats_new_releases_with_options(
                            None,
                            &version_task,
                            previous_task.as_deref(),
                            is_zh,
                            handoff_fallback.as_ref(),
                            &net_opts,
                        )
                        .await
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("What's New task panicked: {e}")));

                let _ = weak_shell.update(app, |shell, cx| {
                    if shell.overlays.whats_new.request_gen != req_id {
                        return;
                    }
                    let force_preview = std::env::var("FABUSHI_FORCE_WHATS_NEW")
                        .ok()
                        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                    let wn_dir = shell.whats_new_storage_dir();
                    if automatic && !force_preview && !claim_whats_new_version(&wn_dir, &version) {
                        return;
                    }
                    let notes = match res {
                        Ok(releases) => WhatsNewNotes::Ready(releases),
                        Err(_) => WhatsNewNotes::Failed,
                    };
                    let should_auto_open = match &notes {
                        WhatsNewNotes::Ready(releases) => !summarize_whats_new(releases).is_empty(),
                        WhatsNewNotes::Failed => true,
                        WhatsNewNotes::Loading => false,
                    };
                    shell.overlays.whats_new.notes = notes;
                    if automatic {
                        shell.overlays.whats_new.open = should_auto_open;
                    }
                    cx.notify();
                });
            },
        )
        .detach();
    }

    /// Renders the OpenBot 1:1 post-update What's New dialog centered over a dimmed backdrop.
    pub fn render_whats_new_overlay(
        &self,
        vp_w: f32,
        vp_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.theme_state.palette;
        let ob = pal.openbot_palette();
        let is_dark = pal.mode.is_dark();
        let is_zh = self.theme_state.is_chinese_locale;
        let wn = &self.overlays.whats_new;

        let card_w = (vp_w - 32.0).clamp(300.0, 480.0);
        let card_max_h = (vp_h - 48.0).clamp(320.0, 640.0);

        let backdrop_bg = if is_dark {
            rgba(0x00000094)
        } else {
            rgba(0x0000005C)
        };
        let card_bg = ob.bg_sidebar();
        let card_border = ob.border_strong_hairline();
        let hairline = ob.border_hairline();
        let hover_bg = ob.hover();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();
        let warning_col = ob.warning();

        let (logo_bg_rgb, logo_eye_rgb) = if is_dark {
            (0xF0F0F0, 0x040007)
        } else {
            (0x1C1C1E, 0xF5F5F6)
        };

        let releases: &[WhatsNewRelease] = match &wn.notes {
            WhatsNewNotes::Ready(rels) => rels.as_slice(),
            _ => &[],
        };
        let summary = summarize_whats_new(releases);
        let top_date = releases
            .first()
            .map(|r| r.date.as_str())
            .filter(|d| !d.is_empty());

        let title_str = if is_zh {
            "Fabushi 的新功能"
        } else {
            "What’s new in Fabushi"
        };
        let subtitle_str = format_whats_new_version_line(
            &wn.version,
            wn.previous_version.as_deref(),
            top_date,
            is_zh,
        );

        let body_content: AnyElement = match &wn.notes {
            WhatsNewNotes::Loading => div()
                .id("whats-new-loading-state")
                .w_full()
                .py(px(36.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(text_muted)
                        .child(if is_zh {
                            "正在加载更新日志…"
                        } else {
                            "Loading the release notes…"
                        }),
                )
                .into_any_element(),

            WhatsNewNotes::Failed => div()
                .id("whats-new-failed-state")
                .w_full()
                .py(px(28.0))
                .px(px(12.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.0))
                .child(render_triangle_alert_icon(24.0, warning_col))
                .child(
                    div()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(if is_zh {
                            "更新日志加载失败"
                        } else {
                            "The release notes did not load"
                        }),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(relative(1.45))
                        .text_color(text_muted)
                        .text_center()
                        .child(if is_zh {
                            "请确认网络已连接后重试。完整更新日志也会列出所有改动。"
                        } else {
                            "Make sure that you are online and try again. The full changelog also shows all changes."
                        }),
                )
                .child(
                    div()
                        .id("whats-new-retry-btn")
                        .mt(px(8.0))
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(card_border)
                        .hover(move |s| s.bg(hover_bg))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_pri)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.retry_whats_new_dialog(cx);
                            }),
                        )
                        .child(if is_zh { "重试" } else { "Retry" }),
                )
                .into_any_element(),

            WhatsNewNotes::Ready(_) if summary.is_empty() => div()
                .id("whats-new-empty-state")
                .w_full()
                .py(px(28.0))
                .px(px(12.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(if is_zh {
                            "该版本没有新功能"
                        } else {
                            "No new features in this version"
                        }),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(relative(1.45))
                        .text_color(text_muted)
                        .text_center()
                        .child(if is_zh {
                            "该版本没有可在此展示的更新说明。完整更新日志会列出所有改动。"
                        } else {
                            "This version has no notes to show here. The full changelog shows all changes."
                        }),
                )
                .into_any_element(),

            WhatsNewNotes::Ready(_) => {
                let mut stack = div().w_full().flex().flex_col().gap(px(22.0));

                if !summary.notices.is_empty() {
                    let notice_bg = with_alpha(warning_col, if is_dark { 0.10 } else { 0.08 });
                    let notice_border = with_alpha(warning_col, 0.28);
                    let notice_dash = with_alpha(warning_col, 0.72);
                    let notice_title = if is_zh {
                        "更新后请完成这些操作"
                    } else {
                        "Do this after the update"
                    };

                    let mut notice_list = div().w_full().flex().flex_col().gap(px(10.0));
                    for notice in &summary.notices {
                        notice_list = notice_list.child(render_whats_new_item(
                            notice,
                            notice_dash,
                            text_pri,
                            text_muted,
                        ));
                    }

                    stack = stack.child(
                        div()
                            .id("whats-new-notices-card")
                            .w_full()
                            .px(px(16.0))
                            .pt(px(12.0))
                            .pb(px(15.0))
                            .rounded(px(12.0))
                            .bg(notice_bg)
                            .border_1()
                            .border_color(notice_border)
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(render_triangle_alert_icon(15.0, warning_col))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(warning_col)
                                            .child(notice_title),
                                    ),
                            )
                            .child(notice_list),
                    );
                }

                let has_non_fix_content = !summary.notices.is_empty()
                    || summary
                        .groups
                        .iter()
                        .any(|g| g.kind != WhatsNewGroupType::Fixed);

                for group in &summary.groups {
                    let tone = match group.kind {
                        WhatsNewGroupType::Added => {
                            if is_dark {
                                rgb(0xD6ADF2)
                            } else {
                                rgb(0x7C3AED)
                            }
                        }
                        WhatsNewGroupType::Changed => ob.accent_text(),
                        WhatsNewGroupType::Fixed => ob.success(),
                    };
                    let badge_bg = with_alpha(tone, 0.14);
                    let dash_col = with_alpha(tone, 0.72);
                    let count = group.items.len();
                    let collapsible = group.kind == WhatsNewGroupType::Fixed
                        && count > OPEN_FIX_LIMIT
                        && has_non_fix_content;
                    let expanded = wn.fixes_expanded;

                    let mut section = div().w_full().flex().flex_col().gap(px(12.0)).child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(tone))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(tone)
                                    .child(group.kind.localized_label(is_zh)),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(badge_bg)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tone)
                                    .child(count.to_string()),
                            ),
                    );

                    if !collapsible || expanded {
                        let mut list = div().w_full().flex().flex_col().gap(px(12.0));
                        for item in &group.items {
                            list = list.child(render_whats_new_item(
                                item, dash_col, text_pri, text_muted,
                            ));
                        }
                        section = section.child(list);
                    }

                    if collapsible {
                        let toggle_label = if expanded {
                            if is_zh {
                                "隐藏修复项".to_string()
                            } else {
                                "Hide fixes".to_string()
                            }
                        } else if is_zh {
                            format!("显示 {count} 项修复")
                        } else if count == 1 {
                            "Show 1 fix".to_string()
                        } else {
                            format!("Show {count} fixes")
                        };

                        section = section.child(
                            div().w_full().flex().items_center().child(
                                div()
                                    .id("whats-new-toggle-fixes-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_muted)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.overlays.whats_new.fixes_expanded =
                                                !this.overlays.whats_new.fixes_expanded;
                                            cx.notify();
                                        }),
                                    )
                                    .child(toggle_label)
                                    .child(render_chevron_icon(14.0, expanded, text_muted)),
                            ),
                        );
                    }

                    stack = stack.child(section);
                }

                stack.into_any_element()
            }
        };

        let changelog_label = if is_zh {
            "完整更新日志"
        } else {
            "Full changelog"
        };
        let done_label = if is_zh { "知道了" } else { "Got it" };

        let card = div()
            .id("whats-new-dialog-card")
            .relative()
            .w(px(card_w))
            .max_h(px(card_max_h))
            .rounded(px(18.0))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // Top-right close button (`×`)
            .child(
                div()
                    .id("whats-new-close-btn")
                    .absolute()
                    .top(px(12.0))
                    .right(px(12.0))
                    .w(px(28.0))
                    .h(px(28.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_whats_new_dialog(cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::Close, 14.0, text_muted)),
            )
            // Centered header: 56px AppLogo + title + version/date subtitle
            .child(
                div()
                    .id("whats-new-header")
                    .w_full()
                    .pt(px(32.0))
                    .px(px(24.0))
                    .pb(px(16.0))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .mb(px(12.0))
                            .w(px(56.0))
                            .h(px(56.0))
                            .rounded(px(14.0))
                            .bg(rgb(logo_bg_rgb))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(24.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(logo_eye_rgb))
                            .child("F"),
                    )
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text_pri)
                            .text_center()
                            .child(title_str),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(text_muted)
                            .text_center()
                            .child(subtitle_str),
                    ),
            )
            // Scrollable changelog body
            .child(
                div()
                    .id("whats-new-body-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_y_scroll()
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .child(body_content),
            )
            // Footer actions: Full changelog (left) + Got it (right)
            .child(
                div()
                    .id("whats-new-actions")
                    .w_full()
                    .flex_shrink_0()
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(hairline)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("whats-new-changelog-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(9.0))
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_sec)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_whats_new_changelog(cx);
                                }),
                            )
                            .child(changelog_label)
                            .child(render_external_link_icon(13.5, text_muted)),
                    )
                    .child(
                        div()
                            .id("whats-new-done-btn")
                            .cursor_pointer()
                            .px(px(18.0))
                            .py(px(8.0))
                            .rounded(px(10.0))
                            .bg(ob.surface_light())
                            .hover(|s| s.opacity(0.90))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_whats_new_dialog(cx);
                                }),
                            )
                            .child(done_label),
                    ),
            );

        div()
            .id("whats-new-overlay-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(backdrop_bg)
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_whats_new_dialog(cx);
                }),
            )
            .child(card)
            .into_any_element()
    }
}
