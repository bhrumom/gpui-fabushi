//! Integration tests for right-sidebar MiniApp tabs, universal tab-to-floating-window drag/drop,
//! strict per-chat floating window binding, cross-contact rebinding, and per-chat bot awareness.

use gpui_telegram_desktop::components::bots::bot_attach_web_view::{
    BotAttachWebView, MiniAppPresentationMode,
};
use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::{
    OpenBotRightSidePanelState, WorkspaceCustomTab, WorkspaceCustomTabKind,
};
use gpui_telegram_desktop::views::app_shell::shell_floating_tabs::{
    FLOATING_WINDOW_MIN_H, FLOATING_WINDOW_MIN_W, FloatingTabContent, ShellFloatingTabsState,
    fence_chat_floating_tabs_context,
};
use gpui_telegram_desktop::views::openbot::side_panel::{
    SidePanelPaneKind, SidePanelSettingsTarget,
};

fn sample_page(id: &str, title: &str, body: &str) -> WorkspaceCustomTab {
    let mut t = WorkspaceCustomTab::new(
        id.to_string(),
        WorkspaceCustomTabKind::Page,
        1,
        true,
        "/tmp".to_string(),
    );
    t.title = title.to_string();
    t.body = body.to_string();
    t
}

#[test]
fn floating_windows_are_strictly_isolated_per_chat_until_manually_moved() {
    let mut state = ShellFloatingTabsState::new();
    let w1 = state.add_window(
        101,
        FloatingTabContent::BrowserTab {
            tab_id: "tab-x".to_string(),
            title: "X Timeline".to_string(),
            url: "https://x.com/home".to_string(),
        },
        None,
    );
    let w2 = state.add_window(
        202,
        FloatingTabContent::CustomTab(sample_page("p1", "税表笔记", "Q4 增值税汇总")),
        None,
    );

    assert_eq!(state.windows_for_chat(101).len(), 1);
    assert_eq!(state.windows_for_chat(101)[0].id, w1);
    assert_eq!(state.windows_for_chat(202).len(), 1);
    assert_eq!(state.windows_for_chat(202)[0].id, w2);
    assert!(state.windows_for_chat(303).is_empty());

    // Dragging floating window onto another bot/contact in the left contact list rebinds it.
    assert!(state.move_window_to_chat(&w1, 202));
    assert!(state.windows_for_chat(101).is_empty());
    assert_eq!(state.windows_for_chat(202).len(), 2);
    assert_eq!(state.floating_count_by_chat().get(&101), None);
    assert_eq!(state.floating_count_by_chat().get(&202), Some(&2));
}

#[test]
fn detached_and_visible_browser_tabs_respect_chat_binding_and_collapsed_state() {
    let mut state = ShellFloatingTabsState::new();
    let w = state.add_window(
        55,
        FloatingTabContent::BrowserTab {
            tab_id: "tab-42".to_string(),
            title: "Docs".to_string(),
            url: "https://example.com".to_string(),
        },
        None,
    );
    assert!(state.detached_browser_tab_ids().contains("tab-42"));
    assert!(
        state
            .visible_browser_tab_ids_for_chat(Some(55))
            .contains("tab-42")
    );
    assert!(
        !state
            .visible_browser_tab_ids_for_chat(Some(99))
            .contains("tab-42")
    );

    state.toggle_collapsed(&w);
    assert!(
        !state
            .visible_browser_tab_ids_for_chat(Some(55))
            .contains("tab-42")
    );
    assert!(state.detached_browser_tab_ids().contains("tab-42"));
}

#[test]
fn fence_chat_floating_tabs_context_uses_fresh_random_nonce_and_strips_empty() {
    assert!(fence_chat_floating_tabs_context(10, "   ").is_none());
    let f1 = fence_chat_floating_tabs_context(42, "Title: Demo\nURL: https://example.com")
        .expect("should fence non-empty content");
    assert!(f1.contains("chat_id=42"));
    assert!(f1.contains("<fabushi_chat_floating_tabs nonce=\""));
    assert!(f1.contains("</fabushi_chat_floating_tabs>"));
    assert!(f1.contains("Title: Demo"));

    let f2 = fence_chat_floating_tabs_context(42, "Title: Demo\nURL: https://example.com")
        .expect("should fence non-empty content");
    assert_ne!(f1, f2, "each fence must generate a fresh random nonce");
}

#[test]
fn right_sidebar_miniapps_pane_and_custom_tab_detach_dock_round_trip() {
    assert!(SidePanelPaneKind::ALL.contains(&SidePanelPaneKind::MiniApps));
    assert_eq!(SidePanelPaneKind::MiniApps.as_str(), "miniapps");
    assert_eq!(SidePanelPaneKind::parse("miniapps"), Some(SidePanelPaneKind::MiniApps));
    assert_eq!(SidePanelPaneKind::parse("小程序"), Some(SidePanelPaneKind::MiniApps));
    assert_eq!(SidePanelPaneKind::MiniApps.label(), "Mini Apps");
    assert_eq!(
        SidePanelPaneKind::MiniApps.localized_tab_label(SidePanelSettingsTarget::Assistant, true),
        "小程序"
    );
    assert_eq!(
        SidePanelPaneKind::MiniApps.localized_tab_label(SidePanelSettingsTarget::Assistant, false),
        "Mini Apps"
    );

    let mut panel = OpenBotRightSidePanelState::default();
    let tid = panel.open_custom_tab(WorkspaceCustomTabKind::Page, true, "/tmp".to_string());
    assert_eq!(panel.active_custom_tab_id.as_deref(), Some(tid.as_str()));

    let detached = panel
        .detach_custom_tab(&tid)
        .expect("custom tab should detach cleanly for floating");
    assert_eq!(detached.id, tid);
    assert!(panel.active_custom_tab_id.is_none());
    assert!(panel.custom_tabs.is_empty());

    panel.dock_custom_tab(detached);
    assert_eq!(panel.active_custom_tab_id.as_deref(), Some(tid.as_str()));
    assert_eq!(panel.custom_tabs.len(), 1);
}

#[test]
fn floating_window_z_order_reposition_resize_and_removal() {
    let mut state = ShellFloatingTabsState::new();
    let w1 = state.add_window(
        77,
        FloatingTabContent::CustomTab(sample_page("p1", "Note A", "Alpha content")),
        Some((120.0, 140.0, 800.0, 700.0)),
    );
    let w2 = state.add_window(
        77,
        FloatingTabContent::SidePane(SidePanelPaneKind::Files),
        None,
    );
    let ordered = state.windows_for_chat(77);
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].id, w1);
    assert_eq!(ordered[1].id, w2);

    assert!(state.bring_to_front(&w1));
    let ordered_after = state.windows_for_chat(77);
    assert_eq!(ordered_after[0].id, w2);
    assert_eq!(ordered_after[1].id, w1);

    assert!(state.resize_window(&w1, 50.0, 40.0));
    let w1_ref = state.windows.iter().find(|w| w.id == w1).unwrap();
    assert_eq!(w1_ref.width, FLOATING_WINDOW_MIN_W);
    assert_eq!(w1_ref.height, FLOATING_WINDOW_MIN_H);

    assert!(state.reposition_window(&w1, -100.0, -50.0, 800.0, 700.0));
    let w1_ref = state.windows.iter().find(|w| w.id == w1).unwrap();
    assert!(w1_ref.pos_x >= 12.0 && w1_ref.pos_y >= 12.0);

    let removed = state.remove_window(&w1).expect("window should exist");
    assert_eq!(removed.bound_chat_id, 77);
    assert_eq!(state.windows_for_chat(77).len(), 1);
}

#[test]
fn miniapp_webview_extracts_live_page_text_snapshot_for_bot_awareness() {
    let mut wv = BotAttachWebView::new();
    wv.presentation_mode = MiniAppPresentationMode::FloatingWindow;
    wv.bot_username = "wallet_bot".to_string();
    wv.ui_schema.title = "Wallet Dashboard".to_string();
    wv.handle_bridge_event(
        "gpui_page_text_snapshot",
        r#"{"title":"Wallet Balance","url":"https://app.example.com/wallet","text":"Total balance: 128.50 USDT"}"#,
    );
    let summary = wv.extract_bot_context_summary();
    assert!(summary.contains("Wallet Balance"));
    assert!(summary.contains("https://app.example.com/wallet"));
    assert!(summary.contains("Total balance: 128.50 USDT"));
    assert!(summary.contains("@wallet_bot"));
}

#[test]
fn bottom_left_account_popover_keeps_right_sidebar_miniapp_live_with_dismiss_passthrough() {
    use gpui_telegram_desktop::views::app_shell::webview_occlusion::{
        ShellNativeOcclusionContext, WindowRectPx, account_popover_rect,
    };

    let mut wv = BotAttachWebView::new();
    wv.presentation_mode = MiniAppPresentationMode::SidePanel;
    wv.is_open = true;
    wv.disclaimer_accepted = true;
    assert!(wv.allows_native_webview_keyboard_focus());

    let mut occ_ctx = ShellNativeOcclusionContext::default();
    occ_ctx
        .anchored_popovers
        .push(account_popover_rect(900.0, 10.0, 58.0, 240.0));

    let right_sidebar = WindowRectPx::from_xywh(900.0, 44.0, 540.0, 856.0);
    let decision = occ_ctx.evaluate_for_surface(Some(right_sidebar), true, false);
    wv.set_occlusion_decision(decision);

    assert!(
        !wv.external_modal_occluding,
        "disjoint bottom-left Account Popover must NOT hide right-sidebar Mini App"
    );
    assert!(
        wv.popover_dismiss_passthrough,
        "disjoint right-sidebar Mini App must enable hitTest passthrough to dismiss popover on click"
    );
    assert!(
        !wv.allows_native_webview_keyboard_focus(),
        "WKWebView must not steal keyboard focus while popover is open"
    );

    // Dismissing the popover restores normal interactive focus without ever hiding the WebView.
    let clear_decision = ShellNativeOcclusionContext::default()
        .evaluate_for_surface(Some(right_sidebar), true, false);
    wv.set_occlusion_decision(clear_decision);
    assert!(!wv.external_modal_occluding);
    assert!(!wv.popover_dismiss_passthrough);
    assert!(wv.allows_native_webview_keyboard_focus());
}

#[test]
fn settings_modal_occlusion_preserves_bgra8_freeze_frame_snapshot_until_destroyed() {
    use gpui_telegram_desktop::views::app_shell::webview_occlusion::{
        ShellNativeOcclusionContext, WindowRectPx, bgra8_snapshot_to_render_image,
        snapshot_matches_bounds_aspect,
    };

    let mut wv = BotAttachWebView::new();
    wv.presentation_mode = MiniAppPresentationMode::SidePanel;
    wv.is_open = true;
    wv.disclaimer_accepted = true;

    let mut pixels = vec![0u8; 40 * 80 * 4];
    for px in pixels.chunks_exact_mut(4) {
        px.copy_from_slice(&[240, 200, 160, 255]);
    }
    let img = bgra8_snapshot_to_render_image(40, 80, pixels)
        .expect("valid opaque BGRA8 snapshot must construct RenderImage");
    wv.apply_occlusion_snapshot_image(img, 40, 80);
    assert!(wv.cached_occlusion_snapshot.is_some());
    assert_eq!(wv.cached_occlusion_snapshot_size, Some((40, 80)));
    assert!(!wv.snapshot_dirty);

    let settings_ctx = ShellNativeOcclusionContext {
        has_full_window_modal: true,
        ..Default::default()
    };
    let right_sidebar = WindowRectPx::from_xywh(900.0, 44.0, 400.0, 800.0);
    let decision = settings_ctx.evaluate_for_surface(Some(right_sidebar), true, false);
    wv.set_occlusion_decision(decision);

    assert!(wv.external_modal_occluding);
    assert!(!wv.popover_dismiss_passthrough);
    assert!(
        wv.cached_occlusion_snapshot.is_some(),
        "opening Settings modal must keep cached BGRA8 freeze-frame image so Mini App never black-screens"
    );
    assert!(snapshot_matches_bounds_aspect(
        wv.cached_occlusion_snapshot_size,
        Some(gpui::Bounds {
            origin: gpui::Point {
                x: gpui::px(900.0),
                y: gpui::px(44.0),
            },
            size: gpui::Size {
                width: gpui::px(400.0),
                height: gpui::px(800.0),
            },
        }),
    ));

    // Destroying the WebView clears the cached freeze-frame cleanly.
    wv.destroy_native_webview();
    assert!(wv.cached_occlusion_snapshot.is_none());
    assert!(wv.cached_occlusion_snapshot_size.is_none());
}

#[test]
fn chat_floating_profile_and_side_panel_dropdowns_scope_occlusion_to_their_columns() {
    use gpui_telegram_desktop::views::app_shell::webview_occlusion::{
        ShellNativeOcclusionContext, WindowRectPx, rail_help_menu_rect, rail_more_menu_rect,
    };

    let side_rect = WindowRectPx::from_xywh(920.0, 44.0, 520.0, 856.0);
    let chat_float_rect = WindowRectPx::from_xywh(420.0, 140.0, 380.0, 480.0);

    // Chat floating profile card occludes chat floating windows, NOT the right sidebar.
    let profile_ctx = ShellNativeOcclusionContext {
        chat_floating_profile_open: true,
        ..Default::default()
    };
    assert!(!profile_ctx.evaluate_for_surface(Some(side_rect), true, false).visually_occluded);
    assert!(profile_ctx.evaluate_for_surface(Some(chat_float_rect), false, true).visually_occluded);

    // Right sidebar dropdown occludes docked right sidebar, NOT chat floating windows.
    let sp_drop_ctx = ShellNativeOcclusionContext {
        side_panel_dropdown_open: true,
        ..Default::default()
    };
    assert!(sp_drop_ctx.evaluate_for_surface(Some(side_rect), true, false).visually_occluded);
    assert!(!sp_drop_ctx.evaluate_for_surface(Some(chat_float_rect), false, true).visually_occluded);

    // Left rail More/Help popovers keep both right sidebar and right-of-rail chat floating windows live.
    let rail_ctx = ShellNativeOcclusionContext {
        anchored_popovers: vec![rail_more_menu_rect(900.0, 58.0), rail_help_menu_rect(900.0)],
        ..Default::default()
    };
    let sp_dec = rail_ctx.evaluate_for_surface(Some(side_rect), true, false);
    assert!(!sp_dec.visually_occluded && sp_dec.popover_dismiss_passthrough);
    let fl_dec = rail_ctx.evaluate_for_surface(Some(chat_float_rect), false, true);
    assert!(!fl_dec.visually_occluded && fl_dec.popover_dismiss_passthrough);
}

