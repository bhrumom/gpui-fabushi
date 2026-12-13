//! Live accessibility hover hit-testing (`hover_gen`-fenced), hierarchy stepping, and atomic
//! hide-before-capture (`45ms` compositor flush) workers for **Fabushi Point and Chat (指向提问)**.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fabushi_remote_engine::{
    PointCaptureBundle, PointCaptureRequest, PointInspectResult, capture_point_and_chat_bundle,
    inspect_element_at_point,
};
use fabushi_ui_specs::point_and_chat::{
    AttachedScreenRegion, DisplayViewport, HoveredAncestor, HoveredTarget,
    MAX_ATTACHED_REGIONS, MAX_CONTEXT_LONG_EDGE_PX, PointAndChatMode,
    ScreenRect,
};
use gpui::{AsyncApp, Context, DisplayId, RenderImage, WeakEntity};

use crate::i18n::tr_str;
use crate::views::app_shell::shell_point_and_chat::{
    POPOVER_ACTIVE_CHAT_HEIGHT_PX, POPOVER_EMPTY_HEIGHT_PX,
};
use crate::views::app_shell::shell_state::PointAndChatCapturedRaw;
use crate::views::point_and_chat::{
    PointAttachmentPreview, encoded_image_to_render_image, rgba_to_render_image,
};
use crate::views::shell::AppShell;

/// Compositor flush delay after hiding overlays so the blue highlight frame never appears in captures.
const OVERLAY_HIDE_COMPOSITOR_DELAY_MS: u64 = 45;
const FALLBACK_CLICK_CAPTURE_W: f32 = 320.0;
const FALLBACK_CLICK_CAPTURE_H: f32 = 220.0;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Converts an OS-engine [`PointInspectResult`] into a Layer-0 [`HoveredTarget`].
pub(crate) fn point_inspect_to_hovered_target(
    display_index: usize,
    res: &PointInspectResult,
) -> Option<HoveredTarget> {
    let bounds = ScreenRect::from_array(res.bounds);
    if !bounds.is_valid() {
        return None;
    }
    let window_bounds = res
        .window_bounds
        .map(ScreenRect::from_array)
        .filter(|r| r.is_valid());
    let ancestor_chain: Vec<HoveredAncestor> = res
        .ancestors
        .iter()
        .filter_map(|anc| {
            let rect = ScreenRect::from_array(anc.bounds);
            rect.is_valid().then(|| HoveredAncestor {
                role: anc.role.clone(),
                snippet: anc.snippet.clone(),
                bounds: rect,
            })
        })
        .collect();
    Some(HoveredTarget {
        app_name: res.app_name.clone(),
        process_or_bundle: res.process_or_bundle.clone(),
        window_title: res.window_title.clone(),
        browser_url: res.browser_url.clone(),
        role: res.role.clone(),
        snippet: res.snippet.clone(),
        bounds,
        window_bounds,
        window_id: res.window_id,
        display_index,
        ancestor_chain,
    })
}

/// Computes a fallback `320×220` logical capture rect centered on `(screen_x, screen_y)` clamped to `bounds`.
pub(crate) fn fallback_click_region(screen_x: f32, screen_y: f32, bounds: ScreenRect) -> ScreenRect {
    if !bounds.is_valid() {
        return ScreenRect::new(
            (screen_x - FALLBACK_CLICK_CAPTURE_W * 0.5).max(0.0),
            (screen_y - FALLBACK_CLICK_CAPTURE_H * 0.5).max(0.0),
            FALLBACK_CLICK_CAPTURE_W,
            FALLBACK_CLICK_CAPTURE_H,
        );
    }
    let w = FALLBACK_CLICK_CAPTURE_W.min(bounds.width).max(1.0);
    let h = FALLBACK_CLICK_CAPTURE_H.min(bounds.height).max(1.0);
    let max_x = (bounds.right() - w).max(bounds.x);
    let max_y = (bounds.bottom() - h).max(bounds.y);
    ScreenRect::new(
        (screen_x - w * 0.5).clamp(bounds.x, max_x),
        (screen_y - h * 0.5).clamp(bounds.y, max_y),
        w,
        h,
    )
}

impl AppShell {
    pub(crate) fn resolve_display_for_index(
        &self,
        display_index: usize,
        cx: &gpui::App,
    ) -> (DisplayViewport, Option<DisplayId>) {
        if let Some(found) = self
            .point_and_chat
            .active_displays
            .iter()
            .find(|(vp, _)| vp.display_index == display_index)
            .copied()
        {
            return found;
        }
        let enumerated = self.enumerate_point_displays(cx);
        enumerated
            .iter()
            .find(|(vp, _)| vp.display_index == display_index)
            .or_else(|| enumerated.first())
            .copied()
            .unwrap_or((
                DisplayViewport {
                    display_index,
                    bounds: ScreenRect::new(0.0, 0.0, 1440.0, 900.0),
                    work_area: ScreenRect::new(0.0, 0.0, 1440.0, 900.0),
                    scale_factor: 1.0,
                },
                None,
            ))
    }

    pub(crate) fn handle_point_and_chat_hover_moved(
        &mut self,
        display_index: usize,
        screen_x: f32,
        screen_y: f32,
        cx: &mut Context<Self>,
    ) {
        if self.point_and_chat.machine.mode() != PointAndChatMode::Pointing {
            return;
        }
        let hover_seq = self.point_and_chat.hover_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let hover_gen_arc = Arc::clone(&self.point_and_chat.hover_gen);
        let runtime = self.client.runtime().clone();
        let my_pid = std::process::id();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let inspect_res = runtime
                .spawn_blocking(move || {
                    inspect_element_at_point(screen_x as f64, screen_y as f64, my_pid)
                })
                .await
                .ok()
                .flatten();
            if hover_gen_arc.load(Ordering::Acquire) != hover_seq {
                return;
            }
            let _ = weak.update(app, |shell, _| {
                if hover_gen_arc.load(Ordering::Acquire) != hover_seq
                    || shell.point_and_chat.machine.mode() != PointAndChatMode::Pointing
                {
                    return;
                }
                let hovered = inspect_res
                    .as_ref()
                    .and_then(|r| point_inspect_to_hovered_target(display_index, r));
                shell.point_and_chat.last_hover_inspect =
                    inspect_res.map(|r| (display_index, r));
                shell.point_and_chat.machine.update_hover(hovered);
                let next_hovered = shell.point_and_chat.machine.hovered().cloned();
                let next_depth = shell.point_and_chat.machine.hierarchy_level();
                let mut guard = shell.point_and_chat.shared.write();
                guard.hovered = next_hovered;
                guard.hierarchy_depth = next_depth;
                guard.notify_changed();
            });
        })
        .detach();
    }

    pub(crate) fn handle_point_and_chat_hierarchy_step(&mut self, delta: i32) {
        if self.point_and_chat.machine.mode() != PointAndChatMode::Pointing {
            return;
        }
        let next_depth = self.point_and_chat.machine.step_hierarchy(delta);
        let mut guard = self.point_and_chat.shared.write();
        guard.hierarchy_depth = next_depth;
        guard.notify_changed();
    }

    pub(crate) fn handle_point_and_chat_cancel_overlay(&mut self, cx: &mut Context<Self>) {
        self.close_point_overlays(cx);
        let _ = self.point_and_chat.machine.handle_escape(false);
        let has_existing_session = {
            let guard = self.point_and_chat.shared.read();
            !guard.attachments.is_empty() || !guard.turns.is_empty()
        };
        if has_existing_session {
            let next_mode = if self.point_and_chat.shared.read().is_streaming() {
                PointAndChatMode::Streaming
            } else {
                PointAndChatMode::Composing
            };
            {
                let mut guard = self.point_and_chat.shared.write();
                guard.mode = next_mode;
                guard.hovered = None;
                guard.hierarchy_depth = 0;
                guard.notify_changed();
            }
            let h = if self.point_and_chat.shared.read().turns.is_empty() {
                POPOVER_EMPTY_HEIGHT_PX
            } else {
                POPOVER_ACTIVE_CHAT_HEIGHT_PX
            };
            if let Some((sel, vp, did)) = self.point_and_chat.last_popover_anchor {
                self.open_point_popover_at(sel, vp, did, h, cx);
            } else {
                self.open_point_popover_centered(h, cx);
            }
        } else {
            self.point_and_chat.machine.reset();
            let mut guard = self.point_and_chat.shared.write();
            guard.mode = PointAndChatMode::Idle;
            guard.hovered = None;
            guard.hierarchy_depth = 0;
            guard.notify_changed();
        }
    }

    pub(crate) fn begin_atomic_point_capture(
        &mut self,
        display_index: usize,
        selection_rect: ScreenRect,
        is_marquee: bool,
        matched_inspect: Option<PointInspectResult>,
        selected_hierarchy_level: usize,
        cx: &mut Context<Self>,
    ) {
        self.close_point_overlays(cx);

        self.point_and_chat.capture_gen = self.point_and_chat.capture_gen.wrapping_add(1);
        let cap_gen = self.point_and_chat.capture_gen;
        self.point_and_chat.machine.enter_capturing();
        {
            let mut guard = self.point_and_chat.shared.write();
            guard.mode = PointAndChatMode::Capturing;
            guard.hovered = None;
            guard.hierarchy_depth = 0;
            guard.error_message = None;
            guard.error_needs_provider_settings = false;
            guard.notify_changed();
        }

        let (viewport, display_id) = self.resolve_display_for_index(display_index, cx);
        let clamped_rect = selection_rect.clamp_to(viewport.bounds);
        let effective_rect = if clamped_rect.is_valid() {
            clamped_rect
        } else {
            selection_rect
        };
        let req = PointCaptureRequest {
            display_index,
            selection_logical: effective_rect.to_array(),
            window_logical: matched_inspect.as_ref().and_then(|r| r.window_bounds),
            pad_logical_px: self.preferences.point_and_chat_capture_padding_px.min(48) as f32,
            max_long_edge_px: self
                .preferences
                .point_and_chat_max_long_edge_px
                .clamp(512, 3072),
            max_context_long_edge_px: MAX_CONTEXT_LONG_EDGE_PX,
            include_surrounding_context: self.preferences.point_and_chat_include_context_image,
            run_ocr: self.preferences.point_and_chat_enable_local_ocr,
        };
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor()
                .timer(Duration::from_millis(OVERLAY_HIDE_COMPOSITOR_DELAY_MS))
                .await;

            type DecodedCapture = (
                PointCaptureBundle,
                Option<Arc<RenderImage>>,
                Option<Arc<RenderImage>>,
            );
            let capture_res: Result<DecodedCapture, String> = runtime
                .spawn_blocking(move || {
                    let bundle = capture_point_and_chat_bundle(&req)?;
                    let thumb = rgba_to_render_image(
                        &bundle.thumb_rgba,
                        bundle.thumb_width,
                        bundle.thumb_height,
                    );
                    let full = encoded_image_to_render_image(&bundle.target_png);
                    Ok((bundle, thumb, full))
                })
                .await
                .map_err(|e| format!("Screen capture worker join error: {e}"))
                .and_then(|inner| inner);

            let _ = weak.update(app, |shell, cx| {
                if shell.point_and_chat.capture_gen != cap_gen {
                    return;
                }
                match capture_res {
                    Ok((bundle, thumb_img, full_img)) => {
                        shell.finish_point_capture_success(
                            display_index,
                            effective_rect,
                            viewport,
                            display_id,
                            is_marquee,
                            matched_inspect,
                            selected_hierarchy_level,
                            bundle,
                            thumb_img,
                            full_img,
                            cx,
                        );
                    }
                    Err(err) => {
                        shell.show_point_popover_error(
                            err,
                            false,
                            Some((effective_rect, viewport, display_id)),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_point_capture_success(
        &mut self,
        display_index: usize,
        selection_rect: ScreenRect,
        viewport: DisplayViewport,
        display_id: Option<DisplayId>,
        is_marquee: bool,
        matched_inspect: Option<PointInspectResult>,
        selected_hierarchy_level: usize,
        bundle: PointCaptureBundle,
        thumb_img: Option<Arc<RenderImage>>,
        full_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        if self.point_and_chat.replace_regions_on_next_capture {
            self.point_and_chat.replace_regions_on_next_capture = false;
            self.point_and_chat.machine.clear_regions();
            self.point_and_chat.captured_raw_images.clear();
            self.point_and_chat.sent_region_ids.clear();
            self.point_and_chat.shared.write().attachments.clear();
        }

        self.point_and_chat.next_region_seq = self.point_and_chat.next_region_seq.wrapping_add(1);
        let region_id = format!("region-{}", self.point_and_chat.next_region_seq);

        let (app_name, window_title, browser_url, role, snippet, window_bounds, ax_text) =
            if let Some(ins) = matched_inspect {
                let (eff_role, eff_snippet) = if !is_marquee && selected_hierarchy_level > 0 {
                    ins.ancestors
                        .get(selected_hierarchy_level - 1)
                        .map(|a| (a.role.clone(), a.snippet.clone()))
                        .unwrap_or_else(|| (ins.role.clone(), ins.snippet.clone()))
                } else {
                    (ins.role.clone(), ins.snippet.clone())
                };
                let app = if !ins.app_name.trim().is_empty() {
                    ins.app_name
                } else {
                    ins.process_or_bundle
                };
                let snip = if !eff_snippet.trim().is_empty() {
                    eff_snippet
                } else if !ins.window_title.trim().is_empty() {
                    ins.window_title.clone()
                } else {
                    format!("Region {}×{}", bundle.target_width, bundle.target_height)
                };
                (
                    app,
                    ins.window_title,
                    ins.browser_url,
                    (!eff_role.trim().is_empty()).then_some(eff_role),
                    snip,
                    ins.window_bounds
                        .map(ScreenRect::from_array)
                        .filter(|r| r.is_valid()),
                    ins.ax_text,
                )
            } else {
                (
                    tr_str(self.active_lang_id(), "屏幕区域", "Screen").to_string(),
                    String::new(),
                    None,
                    None,
                    format!("{}×{}", bundle.target_width, bundle.target_height),
                    None,
                    String::new(),
                )
            };

        let region = AttachedScreenRegion {
            id: region_id.clone(),
            app_name,
            window_title,
            browser_url,
            role,
            snippet,
            selection_rect,
            window_bounds,
            display_index,
            width_px: bundle.target_width,
            height_px: bundle.target_height,
            ocr_text: bundle.ocr_text,
            ax_text,
            captured_at_ms: now_epoch_ms(),
            is_marquee,
        };

        self.point_and_chat.machine.finish_capture(region.clone());
        if self.point_and_chat.captured_raw_images.len() >= MAX_ATTACHED_REGIONS {
            self.point_and_chat.captured_raw_images.remove(0);
        }
        self.point_and_chat
            .captured_raw_images
            .push(PointAndChatCapturedRaw {
                region_id,
                target_png: bundle.target_png,
                target_width: bundle.target_width,
                target_height: bundle.target_height,
                context_png: bundle.context_png,
            });

        let ipc_override = self.point_and_chat.ipc_bot_override.take();
        self.refresh_point_and_chat_bots(ipc_override, cx);

        let has_turns = {
            let mut guard = self.point_and_chat.shared.write();
            if guard.attachments.len() >= MAX_ATTACHED_REGIONS {
                guard.attachments.remove(0);
            }
            guard.attachments.push(PointAttachmentPreview {
                region,
                thumbnail: thumb_img,
                full_preview: full_img,
            });
            guard.mode = if guard.is_streaming() {
                PointAndChatMode::Streaming
            } else {
                PointAndChatMode::Composing
            };
            guard.error_message = None;
            guard.error_needs_provider_settings = false;
            guard.notify_changed();
            !guard.turns.is_empty()
        };

        let target_h = if has_turns {
            POPOVER_ACTIVE_CHAT_HEIGHT_PX
        } else {
            POPOVER_EMPTY_HEIGHT_PX
        };
        self.open_point_popover_at(selection_rect, viewport, display_id, target_h, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_remote_engine::PointInspectAncestor;

    #[test]
    fn fallback_click_region_centers_and_clamps_within_display() {
        let display = ScreenRect::new(0.0, 0.0, 1440.0, 900.0);
        assert_eq!(
            fallback_click_region(720.0, 450.0, display),
            ScreenRect::new(560.0, 340.0, 320.0, 220.0)
        );
        assert_eq!(
            fallback_click_region(10.0, 10.0, display),
            ScreenRect::new(0.0, 0.0, 320.0, 220.0)
        );
        assert_eq!(
            fallback_click_region(1435.0, 895.0, display),
            ScreenRect::new(1120.0, 680.0, 320.0, 220.0)
        );
    }

    #[test]
    fn point_inspect_maps_ancestors_and_filters_invalid_rects() {
        let res = PointInspectResult {
            app_name: "Calendar".to_string(),
            process_or_bundle: "com.apple.iCal".to_string(),
            pid: 42,
            window_id: Some(99),
            window_title: "Dec 2026".to_string(),
            browser_url: None,
            role: "AXButton".to_string(),
            snippet: "Launch review".to_string(),
            ax_text: "Launch review 2pm".to_string(),
            bounds: [100.0, 200.0, 180.0, 40.0],
            window_bounds: Some([0.0, 28.0, 1200.0, 800.0]),
            ancestors: vec![
                PointInspectAncestor {
                    role: "AXGroup".to_string(),
                    snippet: "Friday".to_string(),
                    bounds: [80.0, 100.0, 240.0, 600.0],
                },
                PointInspectAncestor {
                    role: "AXInvalid".to_string(),
                    snippet: "Zero".to_string(),
                    bounds: [0.0, 0.0, 0.0, 0.0],
                },
            ],
            ax_available: true,
        };
        let target = point_inspect_to_hovered_target(0, &res).expect("valid hover target");
        assert_eq!(target.app_name, "Calendar");
        assert_eq!(target.ancestor_chain.len(), 1);
        assert_eq!(target.ancestor_chain[0].snippet, "Friday");
    }
}
