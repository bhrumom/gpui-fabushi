//! End-to-end orchestration of **Fabushi Point and Chat (指向提问)** inside `AppShell`:
//! - Global hotkey, system tray, Desktop IPC (`ui.point_and_chat`), Command Palette, and Settings sync
//! - Honest OS Screen Recording & Accessibility preflight (fail-closed; never captures blank frames)
//! - Multi-display overlay & anchored popover window lifecycle + central action routing

use std::sync::Arc;
use std::sync::atomic::Ordering;

use fabushi_harness::point_and_chat::PointAndChatHarnessConfig;
use fabushi_remote_engine::probe_point_permissions;
use fabushi_ui_specs::point_and_chat::{
    DisplayViewport, HotkeySpec, POPOVER_DEFAULT_WIDTH_PX, PointAndChatMode, ScreenRect,
    compute_popover_placement,
};
use gpui::{AsyncApp, Context, DisplayId, WeakEntity};

use crate::i18n::tr_str;
use crate::platform::global_hotkey::{
    GlobalHotkeyStatus, PermissionSettingKind, open_os_permission_settings,
};
use crate::views::app_shell::shell_point_and_chat_capture::fallback_click_region;
use crate::views::point_and_chat::{
    PointAndChatAction, open_point_overlay_window, open_point_popover_window,
};
use crate::views::settings::sections::PointAndChatSettingsEvent;
use crate::views::shell::AppShell;

pub(crate) const POPOVER_EMPTY_HEIGHT_PX: f32 = 246.0;
pub(crate) const POPOVER_ACTIVE_CHAT_HEIGHT_PX: f32 = 410.0;
const POPOVER_PERMISSION_HEIGHT_PX: f32 = 220.0;

impl AppShell {
    /// Initializes Point and Chat hotkey registration, reactive action loop, and Settings observer.
    pub fn init_point_and_chat(&mut self, cx: &mut Context<Self>) {
        if self.point_and_chat.initialized {
            return;
        }
        self.point_and_chat.initialized = true;

        self.sync_point_and_chat_theme_and_locale();
        self.apply_point_and_chat_hotkey_from_preferences(cx);

        if let Some(mut rx) = self.point_and_chat.action_rx.take() {
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                while let Some(action) = rx.recv().await {
                    let ok = weak
                        .update(app, |shell, cx| {
                            shell.handle_point_and_chat_action(action, cx);
                            true
                        })
                        .unwrap_or(false);
                    if !ok {
                        break;
                    }
                }
            })
            .detach();
        }

        cx.observe(&self.settings_router, |shell, router, cx| {
            let events = router.update(cx, |r, _| r.drain_point_and_chat_events());
            for ev in events {
                shell.handle_point_and_chat_settings_event(ev, cx);
            }
        })
        .detach();
    }

    /// Synchronizes active desktop theme palette and UI language into `PointAndChatSharedState`.
    /// O(1) read check when unchanged; wakes floating windows only on real changes.
    pub fn sync_point_and_chat_theme_and_locale(&mut self) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let pal = self.theme_state.palette;
        let needs_update = {
            let guard = self.point_and_chat.shared.read();
            guard.is_zh != is_zh || guard.palette != pal
        };
        if needs_update {
            let mut guard = self.point_and_chat.shared.write();
            guard.is_zh = is_zh;
            guard.palette = pal;
            guard.notify_changed();
        }
    }

    /// Registers or unregisters the OS global hotkey from `self.preferences` and propagates its label
    /// to `PointAndChatSharedState`, system trays, Command Palette, and Settings.
    pub fn apply_point_and_chat_hotkey_from_preferences(&mut self, cx: &mut Context<Self>) {
        let spec_str = self.preferences.point_and_chat_hotkey.clone();
        let status = if self.preferences.point_and_chat_enabled {
            self.point_and_chat.hotkey_manager.register_from_spec(&spec_str)
        } else {
            self.point_and_chat.hotkey_manager.unregister();
            let parsed = HotkeySpec::parse(&spec_str)
                .unwrap_or_else(|_| HotkeySpec::default_for_platform(std::env::consts::OS));
            GlobalHotkeyStatus {
                registered: false,
                active_spec: parsed.to_config_string(),
                display_label: parsed.display_label(cfg!(target_os = "macos")),
                error_or_hint: None,
            }
        };
        self.point_and_chat.hotkey_status = status.clone();

        {
            let mut guard = self.point_and_chat.shared.write();
            if guard.hotkey_label != status.display_label {
                guard.hotkey_label = status.display_label.clone();
                guard.notify_changed();
            }
        }

        let label_opt = (!status.display_label.trim().is_empty())
            .then(|| status.display_label.clone());
        self.remote_host
            .tray_mac
            .set_point_and_chat_hotkey_label(label_opt.clone());
        self.remote_host
            .tray_win
            .set_point_and_chat_hotkey_label(label_opt.clone());
        self.remote_host
            .tray_linux
            .set_point_and_chat_hotkey_label(label_opt);
        if self.remote_host.services_bootstrapped {
            self.sync_remote_tray_status(cx);
        }

        if let Some(ref palette) = self.command_palette {
            let hint = status.display_label.clone();
            palette.update(cx, |p, pcx| {
                p.state.set_point_and_chat_shortcut_hint(hint);
                pcx.notify();
            });
        }

        let perms = probe_point_permissions();
        self.settings_router.update(cx, |sr, scx| {
            sr.sync_point_and_chat_status(status, perms, scx);
        });
    }

    fn persist_point_and_chat_harness_config(&self) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let cfg = PointAndChatHarnessConfig {
            enabled: self.preferences.point_and_chat_enabled,
            hotkey: self.preferences.point_and_chat_hotkey.clone(),
            include_surrounding_context: self.preferences.point_and_chat_include_context_image,
            enable_local_ocr: self.preferences.point_and_chat_enable_local_ocr,
            capture_padding_px: self.preferences.point_and_chat_capture_padding_px.min(48),
            max_long_edge_px: self
                .preferences
                .point_and_chat_max_long_edge_px
                .clamp(512, 3072),
            pin_popover_by_default: self.preferences.point_and_chat_pin_popover_by_default,
        };
        let _ = cfg.save_default();
    }

    /// Handles mutations emitted by the Point and Chat section inside Desktop Settings.
    pub fn handle_point_and_chat_settings_event(
        &mut self,
        ev: PointAndChatSettingsEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            PointAndChatSettingsEvent::SetEnabled(enabled) => {
                self.update_preferences(cx, |p| p.point_and_chat_enabled = enabled);
                self.persist_point_and_chat_harness_config();
                self.apply_point_and_chat_hotkey_from_preferences(cx);
            }
            PointAndChatSettingsEvent::SetHotkey(hotkey) => {
                let canonical = HotkeySpec::parse(&hotkey)
                    .map(|s| s.to_config_string())
                    .unwrap_or(hotkey);
                self.update_preferences(cx, |p| p.point_and_chat_hotkey = canonical);
                self.persist_point_and_chat_harness_config();
                self.apply_point_and_chat_hotkey_from_preferences(cx);
            }
            PointAndChatSettingsEvent::SetIncludeSurroundingContext(include) => {
                self.update_preferences(cx, |p| p.point_and_chat_include_context_image = include);
                self.persist_point_and_chat_harness_config();
            }
            PointAndChatSettingsEvent::SetEnableLocalOcr(enable_ocr) => {
                self.update_preferences(cx, |p| p.point_and_chat_enable_local_ocr = enable_ocr);
                self.persist_point_and_chat_harness_config();
            }
            PointAndChatSettingsEvent::SetCapturePaddingPx(pad_px) => {
                let clamped = pad_px.min(48);
                self.update_preferences(cx, |p| p.point_and_chat_capture_padding_px = clamped);
                self.persist_point_and_chat_harness_config();
            }
            PointAndChatSettingsEvent::SetMaxLongEdgePx(max_edge) => {
                let clamped = max_edge.clamp(512, 3072);
                self.update_preferences(cx, |p| p.point_and_chat_max_long_edge_px = clamped);
                self.persist_point_and_chat_harness_config();
            }
            PointAndChatSettingsEvent::SetPinPopoverByDefault(pin_default) => {
                self.update_preferences(cx, |p| {
                    p.point_and_chat_pin_popover_by_default = pin_default
                });
                self.persist_point_and_chat_harness_config();
            }
            PointAndChatSettingsEvent::OpenPermissionSettings { screen_recording } => {
                open_os_permission_settings(if screen_recording {
                    PermissionSettingKind::ScreenRecording
                } else {
                    PermissionSettingKind::Accessibility
                });
            }
            PointAndChatSettingsEvent::RefreshPermissions => {
                let perms = probe_point_permissions();
                let status = self.point_and_chat.hotkey_status.clone();
                {
                    let mut guard = self.point_and_chat.shared.write();
                    guard.screen_recording_granted = perms.screen_recording_granted;
                    guard.accessibility_granted = perms.accessibility_granted;
                    guard.notify_changed();
                }
                self.settings_router.update(cx, |sr, scx| {
                    sr.sync_point_and_chat_status(status, perms, scx);
                });
            }
            PointAndChatSettingsEvent::TriggerNow => {
                self.trigger_point_and_chat(None, cx);
            }
            PointAndChatSettingsEvent::CopyWaylandCliCommand => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    "fabushi point-and-chat".to_string(),
                ));
            }
        }
    }

    /// Unified trigger entry point called by Global Hotkey, Tray Menu, Desktop IPC, Command Palette,
    /// Settings quick-test, and the in-app top bar quick-trigger button.
    pub fn trigger_point_and_chat(&mut self, ipc_bot_user_id: Option<i64>, cx: &mut Context<Self>) {
        if !self.point_and_chat.overlay_windows.is_empty() && ipc_bot_user_id.is_none() {
            self.handle_point_and_chat_cancel_overlay(cx);
            return;
        }

        self.sync_point_and_chat_theme_and_locale();
        self.point_and_chat.ipc_bot_override = ipc_bot_user_id;
        self.refresh_point_and_chat_bots(ipc_bot_user_id, cx);

        let perms = probe_point_permissions();
        {
            let mut guard = self.point_and_chat.shared.write();
            guard.screen_recording_granted = perms.screen_recording_granted;
            guard.accessibility_granted = perms.accessibility_granted;
            guard.notify_changed();
        }
        let status_snap = self.point_and_chat.hotkey_status.clone();
        self.settings_router.update(cx, |sr, scx| {
            sr.sync_point_and_chat_status(status_snap, perms, scx);
        });

        // Honest fail-closed Screen Recording gate (never capture blank screen or wallpaper).
        if !perms.screen_recording_granted {
            self.close_point_overlays(cx);
            let msg = tr_str(
                self.active_lang_id(),
                "需要系统“屏幕录制”权限才能截取所指向的画面。",
                "Screen Recording permission is required to capture the region you point at.",
            )
            .to_string();
            self.point_and_chat.machine.set_permission_required(msg.clone());
            {
                let mut guard = self.point_and_chat.shared.write();
                guard.mode = PointAndChatMode::PermissionRequired;
                guard.error_message = Some(msg);
                guard.error_needs_provider_settings = false;
                guard.notify_changed();
            }
            self.open_point_popover_centered(POPOVER_PERMISSION_HEIGHT_PX, cx);
            return;
        }

        self.enter_point_overlay_mode(false, cx);
    }

    pub(crate) fn enumerate_point_displays(
        &self,
        cx: &gpui::App,
    ) -> Vec<(DisplayViewport, Option<DisplayId>)> {
        let displays = cx.displays();
        let engine_displays = fabushi_remote_engine::capture::ScreenCaptureEngine::new()
            .list_displays()
            .ok()
            .unwrap_or_default();
        if displays.is_empty() {
            if !engine_displays.is_empty() {
                return engine_displays
                    .iter()
                    .enumerate()
                    .map(|(idx, info)| {
                        let fallback = ScreenRect::new(
                            info.origin_x as f32,
                            info.origin_y as f32,
                            info.logical_width.max(info.width).max(1) as f32,
                            info.logical_height.max(info.height).max(1) as f32,
                        );
                        (
                            build_point_display_viewport(
                                idx,
                                fallback,
                                info.native_display_id,
                                &engine_displays,
                                cfg!(target_os = "macos"),
                            ),
                            None,
                        )
                    })
                    .collect();
            }
            let bounds = ScreenRect::new(0.0, 0.0, 1440.0, 900.0);
            return vec![(
                DisplayViewport {
                    display_index: 0,
                    bounds,
                    work_area: bounds,
                    scale_factor: 1.0,
                },
                None,
            )];
        }
        let is_macos = cfg!(target_os = "macos");
        displays
            .into_iter()
            .enumerate()
            .map(|(idx, display)| {
                let db = display.bounds();
                let gpui_bounds = ScreenRect::new(
                    f32::from(db.origin.x),
                    f32::from(db.origin.y),
                    f32::from(db.size.width).max(1.0),
                    f32::from(db.size.height).max(1.0),
                );
                let did = display.id();
                let viewport = build_point_display_viewport(
                    idx,
                    gpui_bounds,
                    u32::from(did),
                    &engine_displays,
                    is_macos,
                );
                (viewport, Some(did))
            })
            .collect()
    }

    pub(crate) fn close_point_overlays(&mut self, cx: &mut Context<Self>) {
        self.point_and_chat.hover_gen.fetch_add(1, Ordering::AcqRel);
        let handles = std::mem::take(&mut self.point_and_chat.overlay_windows);
        for handle in handles {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    }

    pub(crate) fn close_point_popover_window_only(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.point_and_chat.popover_window.take() {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    }

    pub(crate) fn enter_point_overlay_mode(&mut self, replace_all: bool, cx: &mut Context<Self>) {
        self.close_point_overlays(cx);
        self.close_point_popover_window_only(cx);

        self.point_and_chat.replace_regions_on_next_capture = replace_all;
        self.point_and_chat.last_hover_inspect = None;
        self.point_and_chat.hover_gen.fetch_add(1, Ordering::AcqRel);
        self.point_and_chat.machine.start_pointing();

        let displays = self.enumerate_point_displays(cx);
        self.point_and_chat.active_displays = displays.clone();

        {
            let mut guard = self.point_and_chat.shared.write();
            if guard.attachments.is_empty() && guard.turns.is_empty() {
                guard.pinned = self.preferences.point_and_chat_pin_popover_by_default;
            }
            guard.mode = PointAndChatMode::Pointing;
            guard.hovered = None;
            guard.hierarchy_depth = 0;
            guard.error_message = None;
            guard.error_needs_provider_settings = false;
            guard.notify_changed();
        }

        let mut last_err: Option<String> = None;
        for (viewport, display_id) in displays {
            match open_point_overlay_window(
                viewport,
                display_id,
                Arc::clone(&self.point_and_chat.shared),
                self.point_and_chat.action_tx.clone(),
                cx,
            ) {
                Ok(handle) => self.point_and_chat.overlay_windows.push(handle),
                Err(err) => last_err = Some(err),
            }
        }

        if self.point_and_chat.overlay_windows.is_empty() {
            let err = last_err.unwrap_or_else(|| {
                tr_str(
                    self.active_lang_id(),
                    "无法打开指向提问屏幕覆盖层窗口。",
                    "Failed to open Fabushi Point and Chat overlay window.",
                )
                .to_string()
            });
            self.show_point_popover_error(err, false, None, cx);
        }
    }

    pub(crate) fn open_point_popover_at(
        &mut self,
        selection: ScreenRect,
        viewport: DisplayViewport,
        display_id: Option<DisplayId>,
        preferred_height: f32,
        cx: &mut Context<Self>,
    ) {
        self.close_point_popover_window_only(cx);
        self.point_and_chat.last_popover_anchor = Some((selection, viewport, display_id));
        let placement = compute_popover_placement(
            selection,
            viewport,
            POPOVER_DEFAULT_WIDTH_PX,
            preferred_height,
        );
        match open_point_popover_window(
            placement.bounds,
            display_id,
            Arc::clone(&self.point_and_chat.shared),
            self.point_and_chat.action_tx.clone(),
            cx,
        ) {
            Ok(handle) => {
                self.point_and_chat.popover_window = Some(handle);
            }
            Err(err) => {
                self.show_non_chat_toast(err, 3200, cx);
            }
        }
    }

    pub(crate) fn open_point_popover_centered(&mut self, height: f32, cx: &mut Context<Self>) {
        let displays = self.enumerate_point_displays(cx);
        let (vp, display_id) = displays.into_iter().next().unwrap_or((
            DisplayViewport {
                display_index: 0,
                bounds: ScreenRect::new(0.0, 0.0, 1440.0, 900.0),
                work_area: ScreenRect::new(0.0, 0.0, 1440.0, 900.0),
                scale_factor: 1.0,
            },
            None,
        ));
        self.open_point_popover_at(ScreenRect::default(), vp, display_id, height, cx);
    }

    pub(crate) fn show_point_popover_error(
        &mut self,
        message: String,
        needs_provider_settings: bool,
        anchor: Option<(ScreenRect, DisplayViewport, Option<DisplayId>)>,
        cx: &mut Context<Self>,
    ) {
        self.point_and_chat.machine.set_error(message.clone());
        {
            let mut guard = self.point_and_chat.shared.write();
            guard.mode = PointAndChatMode::Error;
            guard.error_message = Some(message);
            guard.error_needs_provider_settings = needs_provider_settings;
            guard.active_progress_label = None;
            guard.notify_changed();
        }
        if self.point_and_chat.popover_window.is_none() {
            if let Some((sel, vp, did)) = anchor.or(self.point_and_chat.last_popover_anchor) {
                self.open_point_popover_at(sel, vp, did, POPOVER_EMPTY_HEIGHT_PX, cx);
            } else {
                self.open_point_popover_centered(POPOVER_EMPTY_HEIGHT_PX, cx);
            }
        }
    }

    /// Central dispatcher for all [`PointAndChatAction`] events emitted by overlay and popover windows.
    pub fn handle_point_and_chat_action(
        &mut self,
        action: PointAndChatAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            PointAndChatAction::HoverMoved {
                display_index,
                screen_x,
                screen_y,
            } => self.handle_point_and_chat_hover_moved(display_index, screen_x, screen_y, cx),
            PointAndChatAction::HierarchyStep { delta } => {
                self.handle_point_and_chat_hierarchy_step(delta);
            }
            PointAndChatAction::SelectClick {
                display_index,
                screen_x,
                screen_y,
            } => {
                let hierarchy_level = self.point_and_chat.machine.hierarchy_level();
                let hover_bounds = self.point_and_chat.machine.active_hover_bounds();
                let matched_inspect = self
                    .point_and_chat
                    .last_hover_inspect
                    .as_ref()
                    .filter(|(d, _)| *d == display_index)
                    .map(|(_, r)| r.clone());
                let (viewport, _) = self.resolve_display_for_index(display_index, cx);
                let (rect, is_marquee) = match hover_bounds.filter(|r| r.is_valid()) {
                    Some(b) => (b, false),
                    None => (fallback_click_region(screen_x, screen_y, viewport.bounds), true),
                };
                self.begin_atomic_point_capture(
                    display_index,
                    rect,
                    is_marquee,
                    matched_inspect,
                    hierarchy_level,
                    cx,
                );
            }
            PointAndChatAction::SelectMarquee {
                display_index,
                rect,
            } => {
                let (cx_pt, cy_pt) = rect.center();
                let matched_inspect = self
                    .point_and_chat
                    .last_hover_inspect
                    .as_ref()
                    .filter(|(d, r)| {
                        *d == display_index
                            && r.window_bounds
                                .map(ScreenRect::from_array)
                                .is_some_and(|wb| wb.contains(cx_pt, cy_pt))
                    })
                    .map(|(_, r)| r.clone());
                self.begin_atomic_point_capture(display_index, rect, true, matched_inspect, 0, cx);
            }
            PointAndChatAction::CancelOverlay => self.handle_point_and_chat_cancel_overlay(cx),
            PointAndChatAction::SubmitPrompt {
                prompt,
                bot_user_id,
            } => self.handle_point_and_chat_submit_prompt(prompt, bot_user_id, cx),
            PointAndChatAction::StopStreaming => self.handle_point_and_chat_stop_streaming(cx),
            PointAndChatAction::SelectBot { bot_user_id } => {
                self.handle_point_and_chat_select_bot(bot_user_id, cx);
            }
            PointAndChatAction::AddOrRepointRegion { replace_all } => {
                self.enter_point_overlay_mode(replace_all, cx);
            }
            PointAndChatAction::RemoveRegion { region_id } => {
                self.point_and_chat.machine.remove_region(&region_id);
                self.point_and_chat
                    .captured_raw_images
                    .retain(|img| img.region_id != region_id);
                self.point_and_chat.sent_region_ids.remove(&region_id);
                let mut guard = self.point_and_chat.shared.write();
                guard.attachments.retain(|att| att.region.id != region_id);
                guard.notify_changed();
            }
            PointAndChatAction::TogglePin => {
                let pinned = self.point_and_chat.machine.toggle_pin();
                let mut guard = self.point_and_chat.shared.write();
                guard.pinned = pinned;
                guard.notify_changed();
            }
            PointAndChatAction::OpenInFabushi => self.handle_point_and_chat_open_in_fabushi(cx),
            PointAndChatAction::ResolveApproval {
                approval_id,
                approved,
            } => self.handle_point_and_chat_resolve_approval(approval_id, approved, cx),
            PointAndChatAction::OpenPermissionSettings { screen_recording } => {
                open_os_permission_settings(if screen_recording {
                    PermissionSettingKind::ScreenRecording
                } else {
                    PermissionSettingKind::Accessibility
                });
            }
            PointAndChatAction::RetryPermissions => {
                self.trigger_point_and_chat(self.point_and_chat.ipc_bot_override, cx);
            }
            PointAndChatAction::OpenProviderSettings => {
                self.handle_point_and_chat_open_provider_settings(cx);
            }
            PointAndChatAction::DismissPopover => self.handle_point_and_chat_dismiss_popover(cx),
        }
    }
}

/// Builds a [`DisplayViewport`] from a GPUI display handle enriched with authoritative OS display
/// geometry (`DisplayInfoDto` from `ScreenCaptureEngine::list_displays()`).
///
/// On macOS, GPUI `MacDisplay::bounds()` reports `(0, 0)` origin for every monitor, so matching
/// `u32::from(display.id()) == info.native_display_id` (falling back to index) restores real
/// CoreGraphics global origins, logical dimensions, scale factors, `display_index`, and primary
/// menu-bar `work_area` insets.
pub(crate) fn build_point_display_viewport(
    idx: usize,
    gpui_bounds: ScreenRect,
    gpui_native_id: u32,
    engine_displays: &[gpui_telegram_proto::remote_control_contracts::DisplayInfoDto],
    is_macos: bool,
) -> DisplayViewport {
    let matched = engine_displays
        .iter()
        .find(|d| gpui_native_id != 0 && d.native_display_id == gpui_native_id)
        .or_else(|| engine_displays.get(idx));

    if let Some(info) = matched {
        let scale_factor = if info.scale_factor_x100 > 0 {
            (info.scale_factor_x100 as f32 / 100.0).clamp(0.5, 6.0)
        } else if is_macos {
            2.0
        } else {
            1.0
        };
        let logical_w = if is_macos {
            if info.logical_width > 0 {
                info.logical_width as f32
            } else if gpui_bounds.width > 0.0 {
                gpui_bounds.width
            } else if info.width > 0 {
                (info.width as f32 / scale_factor).max(1.0)
            } else {
                1440.0
            }
        } else if gpui_bounds.width > 0.0 {
            gpui_bounds.width
        } else if info.logical_width > 0 {
            info.logical_width as f32
        } else if info.width > 0 {
            (info.width as f32 / scale_factor).max(1.0)
        } else {
            1440.0
        };
        let logical_h = if is_macos {
            if info.logical_height > 0 {
                info.logical_height as f32
            } else if gpui_bounds.height > 0.0 {
                gpui_bounds.height
            } else if info.height > 0 {
                (info.height as f32 / scale_factor).max(1.0)
            } else {
                900.0
            }
        } else if gpui_bounds.height > 0.0 {
            gpui_bounds.height
        } else if info.logical_height > 0 {
            info.logical_height as f32
        } else if info.height > 0 {
            (info.height as f32 / scale_factor).max(1.0)
        } else {
            900.0
        };
        let (ox, oy) = if is_macos {
            (info.origin_x as f32, info.origin_y as f32)
        } else {
            (gpui_bounds.x, gpui_bounds.y)
        };
        let bounds = ScreenRect::new(ox, oy, logical_w.max(1.0), logical_h.max(1.0));
        let top_inset = if is_macos && info.is_primary { 28.0 } else { 0.0 };
        let work_area = ScreenRect::new(
            bounds.x,
            bounds.y + top_inset,
            bounds.width,
            (bounds.height - top_inset).max(1.0),
        );
        return DisplayViewport {
            display_index: info.display_id as usize,
            bounds,
            work_area,
            scale_factor,
        };
    }

    let top_inset = if is_macos && idx == 0 { 28.0 } else { 0.0 };
    let work_area = ScreenRect::new(
        gpui_bounds.x,
        gpui_bounds.y + top_inset,
        gpui_bounds.width,
        (gpui_bounds.height - top_inset).max(1.0),
    );
    DisplayViewport {
        display_index: idx,
        bounds: gpui_bounds,
        work_area,
        scale_factor: if is_macos { 2.0 } else { 1.0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_proto::remote_control_contracts::DisplayInfoDto;

    #[test]
    fn build_point_display_viewport_restores_macos_secondary_origin_and_display_index() {
        let engine = vec![
            DisplayInfoDto {
                display_id: 0,
                name: "Built-in Retina".into(),
                width: 3024,
                height: 1964,
                scale_factor_x100: 200,
                is_primary: true,
                is_virtual: false,
                refresh_hz: 120,
                origin_x: 0,
                origin_y: 0,
                logical_width: 1512,
                logical_height: 982,
                native_display_id: 1,
            },
            DisplayInfoDto {
                display_id: 1,
                name: "External 4K".into(),
                width: 3840,
                height: 2160,
                scale_factor_x100: 200,
                is_primary: false,
                is_virtual: false,
                refresh_hz: 60,
                origin_x: -1920,
                origin_y: -120,
                logical_width: 1920,
                logical_height: 1080,
                native_display_id: 77,
            },
        ];

        // Simulate GPUI MacDisplay::bounds() returning (0, 0) for both monitors, in reversed order.
        let secondary = build_point_display_viewport(
            0,
            ScreenRect::new(0.0, 0.0, 1920.0, 1080.0),
            77,
            &engine,
            true,
        );
        assert_eq!(secondary.display_index, 1);
        assert_eq!(secondary.bounds, ScreenRect::new(-1920.0, -120.0, 1920.0, 1080.0));
        assert_eq!(secondary.work_area, secondary.bounds);
        assert!((secondary.scale_factor - 2.0).abs() < f32::EPSILON);

        let primary = build_point_display_viewport(
            1,
            ScreenRect::new(0.0, 0.0, 1512.0, 982.0),
            1,
            &engine,
            true,
        );
        assert_eq!(primary.display_index, 0);
        assert_eq!(primary.bounds, ScreenRect::new(0.0, 0.0, 1512.0, 982.0));
        assert_eq!(primary.work_area, ScreenRect::new(0.0, 28.0, 1512.0, 954.0));

        // On Windows/Linux (!is_macos), GPUI already provides logical bounds while xcap may report
        // physical origins (e.g. 2880px at 150% scaling); preserve GPUI logical origin & size.
        let win_engine = vec![DisplayInfoDto {
            display_id: 1,
            name: "Secondary HiDPI".into(),
            width: 3840,
            height: 2160,
            scale_factor_x100: 150,
            is_primary: false,
            is_virtual: false,
            refresh_hz: 60,
            origin_x: 2880,
            origin_y: 0,
            logical_width: 2560,
            logical_height: 1440,
            native_display_id: 99,
        }];
        let win_secondary = build_point_display_viewport(
            0,
            ScreenRect::new(1920.0, 0.0, 1920.0, 1080.0),
            99,
            &win_engine,
            false,
        );
        assert_eq!(win_secondary.display_index, 1);
        assert_eq!(win_secondary.bounds, ScreenRect::new(1920.0, 0.0, 1920.0, 1080.0));
        assert_eq!(win_secondary.work_area, win_secondary.bounds);
        assert!((win_secondary.scale_factor - 1.5).abs() < f32::EPSILON);
    }
}
