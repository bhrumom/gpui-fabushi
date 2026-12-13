//! Comprehensive regression tests for desktop text inputs, blinking carets,
//! IME candidate positioning, Settings search focus/preedit, Composer selection/undo,
//! and cross-surface focus exclusivity.

use std::sync::Arc;

use gpui::{
    bounds, point, px, size, App, AppContext, Application, Bounds, Entity, EntityInputHandler,
    WindowBounds, WindowOptions,
};
use gpui_telegram_client::{ClientConfig, TelegramClient};
use gpui_telegram_desktop::components::ui::{
    active_shell_ime_preedit_for, clamp_ime_bounds_to_viewport, compute_caret_blink_phase,
    notify_caret_activity, record_ime_caret_anchor, set_active_shell_ime_preedit,
    CARET_BLINK_HALF_PERIOD_MS, ImeAnchorKey,
};
use gpui_telegram_desktop::theme::TelegramAssetSource;
use gpui_telegram_desktop::views::settings::settings_type::SettingsSectionType;
use gpui_telegram_desktop::views::shell::{ActiveWorkspacePanel, AppShell};
use tempfile::TempDir;

const CHILD_ENV: &str = "GPUI_TEXT_INPUT_IME_CHILD";
const CHILD_TARGET_ENV: &str = "GPUI_TEXT_INPUT_IME_TARGET";
const HEADLESS_SUCCESS: &str = "DESKTOP_TEXT_INPUT_IME_BODY_COMPLETED";

fn finish_headless_child(status: i32, from_exit_handler: bool) -> ! {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    #[cfg(target_os = "macos")]
    if from_exit_handler {
        unsafe extern "C" {
            fn _exit(status: i32) -> !;
        }
        // Do not start the exit-handler chain again from within atexit.
        unsafe { _exit(status) }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = from_exit_handler;
    std::process::exit(status)
}

fn dispatch_headless_target(target: &str, from_exit_handler: bool) -> ! {
    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Application::headless()
            .with_assets(TelegramAssetSource)
            .run(move |cx: &mut App| {
                let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match target_owned.as_str() {
                        "test_settings_nav_search_ime_preedit_and_blur" => {
                            body_settings_nav_search_ime_preedit_and_blur(cx);
                        }
                        "test_composer_mid_text_ime_selection_replace_and_undo" => {
                            body_composer_mid_text_ime_selection_replace_and_undo(cx);
                        }
                        "test_stage_and_composer_focus_exclusivity" => {
                            body_stage_and_composer_focus_exclusivity(cx);
                        }
                        "test_auth_wizard_ime_cancel_does_not_commit" => {
                            body_auth_wizard_ime_cancel_does_not_commit(cx);
                        }
                        "test_macos_window_ime_bounds_never_float_to_top" => {
                            body_macos_window_ime_bounds_never_float_to_top(cx);
                        }
                        "test_composer_focus_and_caret_with_embedded_sidepanel_and_floating_miniapp" => {
                            body_composer_focus_and_caret_with_embedded_sidepanel_and_floating_miniapp(cx);
                        }
                        "test_composer_cmd_a_selects_all_without_deleting_and_partial_drag_selection" => {
                            body_composer_cmd_a_selects_all_without_deleting_and_partial_drag_selection(cx);
                        }
                        "test_composer_selection_delete_via_ime_range_and_delete_key" => {
                            body_composer_selection_delete_via_ime_range_and_delete_key(cx);
                        }
                        "test_webpage_focus_never_jumps_shortcuts_to_composer_and_composer_reclaims_delete" => {
                            body_webpage_focus_never_jumps_shortcuts_to_composer_and_composer_reclaims_delete(cx);
                        }
                        "test_browser_dock_unified_select_all_drag_multiline_and_tuck_avatar" => {
                            body_browser_dock_unified_select_all_drag_multiline_and_tuck_avatar(cx);
                        }
                        "test_unified_editing_parity_across_desktop_inputs" => {
                            body_unified_editing_parity_across_desktop_inputs(cx);
                        }
                        "test_chat_link_opens_in_side_panel_browser_reuses_tab_and_return_to_chat_preserves_page" => {
                            body_chat_link_opens_in_side_panel_browser_reuses_tab_and_return_to_chat_preserves_page(cx);
                        }
                        "test_cef_surface_cjk_ime_preedit_commit_and_anchor" => {
                            body_cef_surface_cjk_ime_preedit_commit_and_anchor(cx);
                        }
                        other => panic!("unknown headless test target: {other}"),
                    }
                }));
                match inner {
                    Ok(()) => {
                        eprintln!("{HEADLESS_SUCCESS}");
                        finish_headless_child(0, from_exit_handler);
                    }
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                            .unwrap_or("panic");
                        eprintln!("[text_input_ime headless panic] {target_owned}: {msg}");
                        finish_headless_child(101, from_exit_handler);
                    }
                }
            });
    }));
    if let Err(payload) = outer {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
            .unwrap_or("panic");
        eprintln!("[text_input_ime outer panic] {target}: {msg}");
        finish_headless_child(101, from_exit_handler);
    }
    eprintln!("headless text_input_ime app returned before the test body completed");
    finish_headless_child(102, from_exit_handler);
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_TEXT_INPUT_HEADLESS_ENTRY: extern "C" fn() = macos_mod_init_text_input_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_text_input_after_constructors() {
    match std::env::var(CHILD_TARGET_ENV) {
        Ok(target) => dispatch_headless_target(&target, true),
        Err(err) => {
            eprintln!("missing text_input_ime headless target: {err}");
            finish_headless_child(102, true);
        }
    }
}

#[cfg(target_os = "macos")]
extern "C" fn macos_mod_init_text_input_entry() {
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        // GPUI also registers Mach-O initializers (including WINDOW_CLASS / PANEL_CLASS).
        // Defer execution until main-thread exit after all constructors have completed.
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> i32;
        }
        if unsafe { atexit(macos_text_input_after_constructors) } != 0 {
            eprintln!("could not register text_input_ime headless exit handler");
            finish_headless_child(102, true);
        }
    }
}

fn run_in_headless_subprocess(test_fn_name: &str) {
    #[cfg(not(target_os = "macos"))]
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        dispatch_headless_target(test_fn_name, false);
    }
    let tmp_dir = TempDir::new().expect("create TempDir");
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.env(CHILD_ENV, "1")
        .env(CHILD_TARGET_ENV, test_fn_name)
        .env("GPUI_TELEGRAM_CONFIG_DIR", tmp_dir.path())
        .env("GPUI_OFFLINE_TEST", "1")
        .arg("--exact");
    #[cfg(target_os = "macos")]
    cmd.arg("__desktop_text_input_ime_child_noop__");
    #[cfg(not(target_os = "macos"))]
    cmd.arg(test_fn_name);
    let output = cmd
        .arg("--nocapture")
        .output()
        .expect("spawn headless test subprocess");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stderr.lines().any(|line| line == HEADLESS_SUCCESS),
        "headless test failed for {test_fn_name} (status {:?}):\nstdout:\n{}\nstderr:\n{stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
    );
}

fn new_test_shell(authenticated: bool, cx: &mut App) -> Entity<AppShell> {
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();
    cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = authenticated;
        s
    })
}

#[test]
fn test_caret_blink_timing_and_viewport_clamping_regression() {
    // 1. Half-period blink rhythm (530ms ON, 530ms OFF)
    assert_eq!(CARET_BLINK_HALF_PERIOD_MS, 530);
    assert_eq!(compute_caret_blink_phase(5000, 5000), (true, 530));
    assert_eq!(compute_caret_blink_phase(5529, 5000), (true, 16));
    assert_eq!(compute_caret_blink_phase(5530, 5000), (false, 530));
    assert_eq!(compute_caret_blink_phase(6059, 5000), (false, 16));
    assert_eq!(compute_caret_blink_phase(6060, 5000), (true, 530));

    // Activity reset is safe to invoke across threads/tests
    notify_caret_activity();

    // 2. Regression for the size_0() canvas bug: element_bounds=(0,0,0,0) -> caret_y=-36px
    // which previously caused macOS to float the IME candidate popup above the window titlebar.
    let viewport = size(px(1440.0), px(900.0));
    let broken_zero_canvas_rect = Bounds::new(point(px(-140.0), px(-36.0)), size(px(0.0), px(0.0)));
    let clamped = clamp_ime_bounds_to_viewport(broken_zero_canvas_rect, viewport);
    assert!(f32::from(clamped.origin.x) >= 8.0);
    assert!(f32::from(clamped.origin.y) >= 8.0);
    assert!(f32::from(clamped.size.width) >= 2.0);
    assert!(f32::from(clamped.size.height) >= 16.0);

    // 3. Valid bottom-anchored composer IME rect is preserved pixel-for-pixel.
    let exact_composer = Bounds::new(point(px(486.0), px(846.0)), size(px(54.0), px(20.0)));
    let kept = clamp_ime_bounds_to_viewport(exact_composer, viewport);
    assert_eq!(kept, exact_composer);

    // 4. Active shell IME preedit mirror isolates per anchor key.
    set_active_shell_ime_preedit(ImeAnchorKey::SettingsNavSearch, Some("shezhi"));
    assert_eq!(
        active_shell_ime_preedit_for(ImeAnchorKey::SettingsNavSearch).as_deref(),
        Some("shezhi")
    );
    assert_eq!(active_shell_ime_preedit_for(ImeAnchorKey::SidebarSearch), None);
    set_active_shell_ime_preedit(ImeAnchorKey::SettingsNavSearch, None);
    assert_eq!(active_shell_ime_preedit_for(ImeAnchorKey::SettingsNavSearch), None);
}

#[test]
fn test_settings_nav_search_ime_preedit_and_blur() {
    run_in_headless_subprocess("test_settings_nav_search_ime_preedit_and_blur");
}

fn body_settings_nav_search_ime_preedit_and_blur(cx: &mut App) {
    let shell = new_test_shell(true, cx);
    shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Settings;
        s.settings_router.update(cx, |sr, scx| {
            sr.is_open = true;
            sr.nav_search_focused = true;
            scx.notify();
        });

        // Typing Pinyin into Settings left-nav search mirrors preedit to SettingsRouter AND global mirror
        s.update_ime_marked_text("shezhi", cx);
        assert_eq!(
            s.settings_router.read(cx).nav_search_ime_preedit.as_deref(),
            Some("shezhi")
        );
        assert_eq!(
            active_shell_ime_preedit_for(ImeAnchorKey::SettingsNavSearch).as_deref(),
            Some("shezhi")
        );
        let (committed, pre) = s.active_text_and_preedit(cx);
        assert_eq!(committed, "");
        assert_eq!(pre.as_deref(), Some("shezhi"));

        // Committing CJK text appends to nav_search_query and clears both preedit mirrors
        s.insert_committed_text("设置", cx);
        assert_eq!(s.settings_router.read(cx).nav_search_query, "设置");
        assert_eq!(s.settings_router.read(cx).nav_search_ime_preedit, None);
        assert_eq!(
            active_shell_ime_preedit_for(ImeAnchorKey::SettingsNavSearch),
            None
        );

        // Selecting a nav tab blurs nav_search_focused and clears any pending preedit
        s.update_ime_marked_text("yuyan", cx);
        assert_eq!(
            s.settings_router.read(cx).nav_search_ime_preedit.as_deref(),
            Some("yuyan")
        );
        s.settings_router.update(cx, |sr, scx| {
            sr.select_nav_tab(SettingsSectionType::Chat, scx);
        });
        assert!(!s.settings_router.read(cx).nav_search_focused);
        assert_eq!(s.settings_router.read(cx).nav_search_ime_preedit, None);

        // Progressive Escape clears query + preedit first, then closes settings
        s.settings_router.update(cx, |sr, _| {
            sr.nav_search_focused = true;
            sr.nav_search_query = "theme".to_string();
            sr.nav_search_ime_preedit = Some("zhuti".to_string());
            assert!(sr.handle_escape_key());
            assert!(sr.is_open);
            assert!(sr.nav_search_query.is_empty());
            assert!(sr.nav_search_ime_preedit.is_none());
            assert!(!sr.handle_escape_key());
            assert!(!sr.is_open);
            assert!(!sr.nav_search_focused);
        });
    });
}

#[test]
fn test_composer_mid_text_ime_selection_replace_and_undo() {
    run_in_headless_subprocess("test_composer_mid_text_ime_selection_replace_and_undo");
}

fn body_composer_mid_text_ime_selection_replace_and_undo(cx: &mut App) {
    let shell = new_test_shell(true, cx);
    shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            c.set_text("你好世界");
            // Place caret between "你好" (6 bytes) and "世界"
            c.ime_machine.cursor_index = "你好".len();
            c.editor.selection_anchor = None;
            ccx.notify();
        });

        // 1. Mid-text IME composition inserts preedit at cursor_index
        s.update_ime_marked_text("ni'hao", cx);
        assert!(s.has_active_ime_preedit(cx));
        assert_eq!(s.composer.read(cx).ime_machine.preedit_text(), Some("ni'hao"));

        // Commit replaces marked text cleanly at cursor_index
        s.insert_committed_text("法布施", cx);
        assert_eq!(s.composer.read(cx).text(), "你好法布施世界");
        assert!(!s.has_active_ime_preedit(cx));

        // 2. Active text selection is replaced on commit and restorable via undo()
        s.composer.update(cx, |c, _| {
            c.set_text("你好世界");
            let mid = "你好".len();
            c.editor.selection_anchor = Some(mid);
            c.ime_machine.cursor_index = "你好世界".len();
        });
        s.insert_committed_text("法布施", cx);
        assert_eq!(s.composer.read(cx).text(), "你好法布施");
        s.composer.update(cx, |c, _| {
            assert!(
                c.editor.undo(&mut c.ime_machine),
                "undo must restore replaced selection"
            );
        });
        assert_eq!(s.composer.read(cx).text(), "你好世界");

        // 3. Starting IME preedit while text is selected deletes the selection first
        s.composer.update(cx, |c, _| {
            let mid = "你好".len();
            c.editor.selection_anchor = Some(mid);
            c.ime_machine.cursor_index = "你好世界".len();
        });
        s.update_ime_marked_text("fa", cx);
        assert_eq!(s.composer.read(cx).text(), "你好");
        assert_eq!(s.composer.read(cx).ime_machine.preedit_text(), Some("fa"));
        assert!(s.composer.read(cx).editor.selection_anchor.is_none());
    });
}

#[test]
fn test_stage_and_composer_focus_exclusivity() {
    run_in_headless_subprocess("test_stage_and_composer_focus_exclusivity");
}

fn body_stage_and_composer_focus_exclusivity(cx: &mut App) {
    let shell = new_test_shell(true, cx);

    // Focus composer first
    shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            ccx.notify();
        });
    });
    assert!(shell.read(cx).composer.read(cx).is_input_focused);

    // Focusing model picker search must blur composer (no dual blinking carets!)
    shell.update(cx, |s, cx| {
        s.stage.update(cx, |st, stcx| {
            st.model_picker_open = true;
            st.model_picker.search_focused = true;
            stcx.notify();
        });
    });
    assert!(
        !shell.read(cx).composer.read(cx).is_input_focused,
        "Focusing model picker search must blur chat composer"
    );

    // Re-focusing composer must blur model picker search
    shell.update(cx, |s, cx| {
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            ccx.notify();
        });
    });
    assert!(
        !shell.read(cx).stage.read(cx).model_picker.search_focused,
        "Focusing composer must blur model picker search"
    );

    // Focusing side-chats search must blur composer
    shell.update(cx, |s, cx| {
        s.stage.update(cx, |st, stcx| {
            st.side_chats_popover_open = true;
            st.side_chats_search_focused = true;
            stcx.notify();
        });
    });
    assert!(
        !shell.read(cx).composer.read(cx).is_input_focused,
        "Focusing side-chats search must blur chat composer"
    );

    // Re-focusing composer must blur side-chats search
    shell.update(cx, |s, cx| {
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            ccx.notify();
        });
    });
    assert!(
        !shell.read(cx).stage.read(cx).side_chats_search_focused,
        "Focusing composer must blur side-chats search"
    );
}

#[test]
fn test_auth_wizard_ime_cancel_does_not_commit() {
    run_in_headless_subprocess("test_auth_wizard_ime_cancel_does_not_commit");
}

fn body_auth_wizard_ime_cancel_does_not_commit(cx: &mut App) {
    let shell = new_test_shell(false, cx);
    shell.update(cx, |s, cx| {
        s.auth_wizard.update(cx, |w, _| {
            w.phone_number.clear();
            w.username_input.clear();
            w.ime.handle_replace_and_mark("nihao");
            assert_eq!(w.ime.ime_preedit.as_deref(), Some("nihao"));
            // Simulating macOS cancelling composition via replace_and_mark("")
            // must clear preedit without committing "nihao".
            w.ime.clear_preedit();
            assert_eq!(w.ime.ime_preedit, None);
            assert!(w.phone_number.is_empty());
            assert!(w.username_input.is_empty());
        });
    });
}

#[test]
fn test_macos_window_ime_bounds_never_float_to_top() {
    run_in_headless_subprocess("test_macos_window_ime_bounds_never_float_to_top");
}

fn body_macos_window_ime_bounds_never_float_to_top(cx: &mut App) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let win = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds(
                    point(px(0.0), px(0.0)),
                    size(px(1280.0), px(800.0)),
                ))),
                show: false,
                ..Default::default()
            },
            |_window, cx| {
                cx.new(|cx| {
                    let mut s = AppShell::new_with_client(client.clone(), cx);
                    s.is_authenticated = true;
                    s
                })
            },
        )
        .expect("open offscreen AppShell window on macOS");

    cx.update_window(win.into(), |root, window, cx| {
        let shell = root.downcast::<AppShell>().expect("AppShell root");
        let _ = window.draw(cx);

        shell.update(cx, |s, cx| {
            s.active_panel = ActiveWorkspacePanel::Chats;
            s.composer.update(cx, |c, ccx| {
                c.is_input_focused = true;
                c.set_text("你好");
                c.ime_machine.cursor_index = "你好".len();
                ccx.notify();
            });
            s.update_ime_marked_text("ni'hao", cx);

            // Even with a degenerate zero-sized element_bounds, fallback must stay in the
            // bottom composer region — NEVER negative/top-edge!
            let zero_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0)));
            let rect_fallback = s
                .bounds_for_range(0..6, zero_bounds, window, cx)
                .expect("composer IME bounds");
            assert!(
                f32::from(rect_fallback.origin.y) > 400.0,
                "Composer IME bounds must stay near bottom, got y={:?}",
                rect_fallback.origin.y
            );

            // Once painted, exact preedit_bounds takes precedence pixel-for-pixel
            let exact_caret = Bounds::new(point(px(520.0), px(744.0)), size(px(2.0), px(20.0)));
            let exact_preedit =
                Bounds::new(point(px(470.0), px(744.0)), size(px(50.0), px(20.0)));
            record_ime_caret_anchor(
                window,
                ImeAnchorKey::Composer,
                exact_caret,
                Some(exact_preedit),
            );
            let rect_exact = s
                .bounds_for_range(0..6, zero_bounds, window, cx)
                .expect("exact preedit bounds");
            assert_eq!(rect_exact, exact_preedit);
        });
    })
    .expect("update offscreen macOS window");
}

#[test]
fn test_composer_focus_and_caret_with_embedded_sidepanel_and_floating_miniapp() {
    run_in_headless_subprocess(
        "test_composer_focus_and_caret_with_embedded_sidepanel_and_floating_miniapp",
    );
}

fn body_composer_focus_and_caret_with_embedded_sidepanel_and_floating_miniapp(cx: &mut App) {
    use gpui_telegram_desktop::components::bots::bot_attach_web_view::MiniAppPresentationMode;
    use gpui_telegram_desktop::views::app_shell::shell_floating_tabs::{
        FloatingTabContent, SidePanelMiniAppTab,
    };

    let shell = new_test_shell(true, cx);

    // 1. Open an embedded Right-Sidebar Mini App (like 全球法布施) and assign miniapp_overlay
    //    exactly as launch_miniapp_with_url_inner / select_side_panel_miniapp_tab does.
    let side_wv = shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.stage.update(cx, |st, _| {
            st.active_chat_id = Some(42);
            st.show_bot_start_bar = false;
        });
        let wv = s.spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
        wv.update(cx, |w, _| {
            w.is_open = true;
            w.disclaimer_accepted = true;
            w.is_loading = false;
            w.is_floating_pip = false;
        });
        let inst_id = s.bot_fusion.side_panel.alloc_miniapp_instance_id();
        s.bot_fusion.side_panel.open_miniapp_tab(SidePanelMiniAppTab {
            instance_id: inst_id,
            bot_username: "fabushi_bot".to_string(),
            short_name: "dharma".to_string(),
            app_title: "全球法布施".to_string(),
            url: "https://example.com/dharma".to_string(),
            app_id: None,
            source_chat_id: Some(42),
            webview: wv.clone(),
        });
        s.miniapps.miniapp_overlay = Some(wv.clone());
        s.miniapps.is_miniapp_minimized = false;

        assert!(
            !s.has_blocking_overlay(cx),
            "SidePanel MiniApp must NOT act as a fullscreen blocking overlay"
        );
        wv
    });

    // 2. Clicking the Composer while SidePanel MiniApp is open must keep is_input_focused = true
    //    across AppShell::render's sync_compose_state_to_composer(false, cx) and preserve IME preedit!
    shell.update(cx, |s, cx| {
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            ccx.notify();
        });
        s.sync_compose_state_to_composer(false, cx);
        assert!(
            s.composer.read(cx).is_input_focused,
            "Clicking composer while SidePanel MiniApp is open must retain focus & blinking caret"
        );
        assert!(
            !s.should_native_webview_own_keyboard(cx),
            "Native WKWebView must NOT own keyboard while Composer is focused"
        );

        s.update_ime_marked_text("ni'hao", cx);
        s.sync_compose_state_to_composer(false, cx);
        assert_eq!(
            s.composer.read(cx).ime_machine.preedit_text(),
            Some("ni'hao"),
            "Active CJK IME preedit in Composer must not be canceled while SidePanel MiniApp is open"
        );
    });

    // 3. Clicking inside the SidePanel MiniApp WKWebView claims native focus and cleanly blurs Composer
    //    so there are no dual cursors and WKWebView retains keyboard focus.
    side_wv.update(cx, |w, wcx| {
        w.pending_native_focus_claim = true;
        wcx.notify();
    });
    shell.update(cx, |s, cx| {
        assert!(
            !s.composer.read(cx).is_input_focused,
            "Native WKWebView focus claim from SidePanel MiniApp must blur Composer"
        );
        assert!(
            s.should_native_webview_own_keyboard(cx),
            "SidePanel MiniApp WKWebView must own keyboard after claiming focus"
        );
    });

    // 4. Clicking back on Composer yields MiniApp keyboard focus (`native_keyboard_focused = false`),
    //    clears stale claims, restores Composer focus + caret, and keeps typing in Composer even
    //    when the SidePanel MiniApp stays open & live.
    shell.update(cx, |s, cx| {
        s.yield_embedded_miniapp_focus_to_host("host_mouse_down", cx);
        assert!(
            !side_wv.read(cx).native_keyboard_focused,
            "Yielding focus back to host must clear native_keyboard_focused on SidePanel MiniApp"
        );
        assert!(
            !s.should_native_webview_own_keyboard(cx),
            "Unfocused SidePanel MiniApp must NOT own keyboard even before Composer sets is_input_focused"
        );
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            ccx.notify();
        });
        s.sync_compose_state_to_composer(false, cx);
        assert!(s.composer.read(cx).is_input_focused);
        assert!(!s.should_native_webview_own_keyboard(cx));

        // Typing & CJK IME into Composer after returning from MiniApp stays strictly in Composer.
        s.update_ime_marked_text("fabushi", cx);
        assert_eq!(s.composer.read(cx).ime_machine.preedit_text(), Some("fabushi"));
        s.insert_committed_text("法布施", cx);
        assert!(s.composer.read(cx).text().contains("法布施"));
        assert!(s.composer.read(cx).is_input_focused);
        assert!(!side_wv.read(cx).native_keyboard_focused);
        assert!(!s.should_native_webview_own_keyboard(cx));

        // Window deactivation keeps open SidePanel MiniApp in BackgroundActive under default-on
        // `keep_awake_when_locked = true`, transitions immediately to Suspended when disabled,
        // and reactivates cleanly to Active.
        assert!(side_wv.read(cx).keep_awake_when_locked());
        s.sync_miniapps_window_active(false, cx);
        assert_eq!(
            side_wv.read(cx).host_power_mode,
            gpui_telegram_desktop::components::bots::bot_attach_web_view::MiniAppHostPowerMode::BackgroundActive
        );
        side_wv.update(cx, |w, wcx| w.set_keep_awake_when_locked(false, wcx));
        assert_eq!(
            side_wv.read(cx).host_power_mode,
            gpui_telegram_desktop::components::bots::bot_attach_web_view::MiniAppHostPowerMode::Suspended
        );
        s.sync_miniapps_window_active(true, cx);
        assert_eq!(
            side_wv.read(cx).host_power_mode,
            gpui_telegram_desktop::components::bots::bot_attach_web_view::MiniAppHostPowerMode::Active
        );
        side_wv.update(cx, |w, wcx| w.set_keep_awake_when_locked(true, wcx));
    });

    // 5. FloatingWindow MiniApp bound to active chat must likewise allow Composer focus & two-way handoff.
    let float_wv = shell.update(cx, |s, cx| {
        s.bot_fusion.side_panel.state.open = false;
        let wv = s.spawn_miniapp_webview_entity(MiniAppPresentationMode::FloatingWindow, cx);
        wv.update(cx, |w, _| {
            w.is_open = true;
            w.disclaimer_accepted = true;
            w.is_loading = false;
            w.is_floating_pip = false;
        });
        let inst_id = s.bot_fusion.side_panel.alloc_miniapp_instance_id();
        s.floating_tabs.add_window(
            42,
            FloatingTabContent::MiniApp(SidePanelMiniAppTab {
                instance_id: inst_id,
                bot_username: "fabushi_bot".to_string(),
                short_name: "dharma_float".to_string(),
                app_title: "悬浮法布施".to_string(),
                url: "https://example.com/dharma".to_string(),
                app_id: None,
                source_chat_id: Some(42),
                webview: wv.clone(),
            }),
            None,
        );
        s.miniapps.miniapp_overlay = Some(wv.clone());
        s.miniapps.is_miniapp_minimized = false;

        assert!(!s.has_blocking_overlay(cx));
        s.sync_compose_state_to_composer(false, cx);
        assert!(
            s.composer.read(cx).is_input_focused,
            "FloatingWindow MiniApp must NOT wipe Composer focus"
        );
        assert!(!s.should_native_webview_own_keyboard(cx));
        wv
    });
    float_wv.update(cx, |w, wcx| {
        w.pending_native_focus_claim = true;
        wcx.notify();
    });
    shell.update(cx, |s, cx| {
        assert!(!s.composer.read(cx).is_input_focused);
        assert!(float_wv.read(cx).native_keyboard_focused);
        assert!(s.should_native_webview_own_keyboard(cx));

        // Returning focus to Composer yields FloatingWindow MiniApp immediately.
        s.yield_embedded_miniapp_focus_to_host("host_mouse_down", cx);
        assert!(!float_wv.read(cx).native_keyboard_focused);
        assert!(!s.should_native_webview_own_keyboard(cx));
    });

    // 6. Legacy fullscreen ModalSheet MiniApp MUST still block Composer focus.
    shell.update(cx, |s, cx| {
        let modal_wv = s.spawn_miniapp_webview_entity(MiniAppPresentationMode::ModalSheet, cx);
        modal_wv.update(cx, |w, _| {
            w.is_open = true;
            w.disclaimer_accepted = true;
            w.is_loading = false;
            w.is_floating_pip = false;
        });
        s.miniapps.miniapp_overlay = Some(modal_wv);
        s.miniapps.is_miniapp_minimized = false;
        s.composer.update(cx, |c, _| c.is_input_focused = true);

        assert!(
            s.has_blocking_overlay(cx),
            "ModalSheet MiniApp MUST remain a blocking overlay"
        );
        s.sync_compose_state_to_composer(false, cx);
        assert!(
            !s.composer.read(cx).is_input_focused,
            "ModalSheet MiniApp MUST blur Composer"
        );
    });
}

#[test]
fn test_composer_cmd_a_selects_all_without_deleting_and_partial_drag_selection() {
    run_in_headless_subprocess(
        "test_composer_cmd_a_selects_all_without_deleting_and_partial_drag_selection",
    );
}

fn body_composer_cmd_a_selects_all_without_deleting_and_partial_drag_selection(cx: &mut App) {
    let shell = new_test_shell(true, cx);
    shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            c.set_text("但是到底是对是错");
            ccx.notify();
        });

        // 1. Regression: Cmd+A MUST select all text in Composer and MUST NOT wipe/delete it.
        assert!(s.handle_shortcut_key("a", false, cx));
        assert_eq!(
            s.composer.read(cx).text(),
            "但是到底是对是错",
            "Cmd+A MUST NOT clear or delete text in the composer"
        );
        assert_eq!(
            s.composer
                .read(cx)
                .editor
                .selected_text(&s.composer.read(cx).ime_machine),
            Some("但是到底是对是错"),
            "Cmd+A MUST select the entire composer text"
        );

        // Cmd+C copies the full selection without mutating text; Backspace deletes it; Cmd+Z restores it.
        assert!(s.handle_shortcut_key("c", false, cx));
        assert_eq!(s.composer.read(cx).text(), "但是到底是对是错");
        if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text()) {
            assert_eq!(clip, "但是到底是对是错");
        }
        assert!(s.handle_non_char_key_with_alt("backspace", false, false, cx));
        assert_eq!(s.composer.read(cx).text(), "");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(s.composer.read(cx).text(), "但是到底是对是错");

        // Cmd+Shift+A still toggles Auto-Accept without deleting composer text.
        let prev_auto = s.auto_accept_enabled;
        assert!(s.handle_shortcut_key("a", true, cx));
        assert_ne!(s.auto_accept_enabled, prev_auto);
        assert_eq!(s.composer.read(cx).text(), "但是到底是对是错");

        // 2. Partial mouse drag selection (right-to-left & left-to-right) on CJK text.
        s.composer.update(cx, |c, _| {
            // Drag backwards from end of "但是到底是对是错" to after "但是到底" -> selects "是对是错"
            c.begin_text_selection("但是到底是对是错".len(), 1, false);
            assert!(c.update_text_selection_drag("但是到底".len()));
            c.finish_text_selection_drag();
            assert_eq!(c.editor.selected_text(&c.ime_machine), Some("是对是错"));
        });

        // Cmd+X cuts ONLY the selected portion and Cmd+Z restores it cleanly.
        assert!(s.handle_shortcut_key("x", false, cx));
        assert_eq!(s.composer.read(cx).text(), "但是到底");
        if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text()) {
            assert_eq!(clip, "是对是错");
        }
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(s.composer.read(cx).text(), "但是到底是对是错");
        assert!(s.handle_shortcut_key("z", true, cx));
        assert_eq!(s.composer.read(cx).text(), "但是到底");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(s.composer.read(cx).text(), "但是到底是对是错");

        // Left-to-right drag selects "到底" and typing replaces ONLY "到底".
        s.composer.update(cx, |c, _| {
            c.begin_text_selection("但是".len(), 1, false);
            assert!(c.update_text_selection_drag("但是到底".len()));
            c.finish_text_selection_drag();
            assert_eq!(c.editor.selected_text(&c.ime_machine), Some("到底"));
        });
        s.insert_committed_text("究竟", cx);
        assert_eq!(s.composer.read(cx).text(), "但是究竟是对是错");

        // 3. Double-click word selection + drag extension & triple-click line selection.
        s.composer.update(cx, |c, _| {
            c.set_text("hello world 测试\n第二行内容");
            c.begin_text_selection("hel".len(), 2, false);
            assert_eq!(c.editor.selected_text(&c.ime_machine), Some("hello"));
            assert!(c.update_text_selection_drag("hello wor".len()));
            c.finish_text_selection_drag();
            assert_eq!(c.editor.selected_text(&c.ime_machine), Some("hello world"));

            c.begin_text_selection("hello world 测试\n第二".len(), 3, false);
            c.finish_text_selection_drag();
            assert_eq!(c.editor.selected_text(&c.ime_machine), Some("第二行内容"));
        });

        // 4. Cmd+Shift+Left / Cmd+Left / Cmd+Backspace editing shortcuts on Composer.
        s.composer.update(cx, |c, _| {
            c.set_text("第一行\n但是到底是对是错");
            c.ime_machine.cursor_index = c.text().len();
            c.editor.selection_anchor = None;
        });
        assert!(s.handle_shortcut_key("left", true, cx));
        assert_eq!(
            s.composer
                .read(cx)
                .editor
                .selected_text(&s.composer.read(cx).ime_machine),
            Some("但是到底是对是错")
        );
        assert!(s.handle_shortcut_key("backspace", false, cx));
        assert_eq!(s.composer.read(cx).text(), "第一行\n");

        // 5. Cmd+A MUST NEVER wipe non-composer fields either (SidebarSearch, PasscodeLock, AuthWizard).
        s.sidebar.update(cx, |sb, _| {
            sb.focus_search();
            sb.set_search_query("法布施搜索");
        });
        assert!(s.handle_shortcut_key("a", false, cx));
        assert_eq!(s.sidebar.read(cx).search_query, "法布施搜索");
        s.sidebar.update(cx, |sb, _| sb.search_focused = false);

        s.overlays.is_passcode_locked = true;
        s.overlays.passcode_unlock_input = "2468".to_string();
        assert!(s.handle_shortcut_key("a", false, cx));
        assert_eq!(s.overlays.passcode_unlock_input, "2468");
        s.overlays.is_passcode_locked = false;

        s.overlays.login_modal_open = true;
        s.auth_wizard.update(cx, |w, _| {
            w.username_input = "fabushi_user".to_string();
            w.email_input = "fabushi@example.com".to_string();
            w.phone_number = "13800138000".to_string();
        });
        assert!(s.handle_shortcut_key("a", false, cx));
        assert_eq!(s.auth_wizard.read(cx).username_input, "fabushi_user");
        assert_eq!(s.auth_wizard.read(cx).phone_number, "13800138000");
        assert!(s.auth_wizard.read(cx).active_field_selected_all);
        // Forward delete key also clears selected-all field in AuthWizard
        assert!(s.handle_non_char_key_with_alt("delete", false, false, cx));
        assert_eq!(s.auth_wizard.read(cx).username_input, "");
        assert!(!s.auth_wizard.read(cx).active_field_selected_all);
        s.overlays.login_modal_open = false;
    });
}

#[test]
fn test_composer_selection_delete_via_ime_range_and_delete_key() {
    run_in_headless_subprocess("test_composer_selection_delete_via_ime_range_and_delete_key");
}

fn body_composer_selection_delete_via_ime_range_and_delete_key(cx: &mut App) {
    use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::WorkspaceCustomTabKind;

    let shell = new_test_shell(true, cx);
    shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            c.set_text("你好世界测试");
            ccx.notify();
        });

        // 1. macOS / Wayland / X11 IME deletes selected CJK range via replace_text_in_range(Some(r16), "")
        s.composer.update(cx, |c, _| {
            c.editor
                .set_selection_range(&mut c.ime_machine, "你好".len(), "你好世界".len());
        });
        s.commit_replace_text_in_utf16_range(Some(2..4), "", cx);
        assert_eq!(
            s.composer.read(cx).text(),
            "你好测试",
            "IME replace_text_in_range(Some(range), \"\") must delete the selected UTF-16 range"
        );
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(
            s.composer.read(cx).text(),
            "你好世界测试",
            "Cmd+Z must restore text deleted via IME replace_text_in_range"
        );

        // 2. IME calls replace_text_in_range(None, "") while text is selected (NSNotFound path)
        s.composer.update(cx, |c, _| {
            c.editor
                .set_selection_range(&mut c.ime_machine, "你".len(), "你好世".len());
        });
        s.commit_replace_text_in_utf16_range(None, "", cx);
        assert_eq!(
            s.composer.read(cx).text(),
            "你界测试",
            "IME replace_text_in_range(None, \"\") with active selection must delete selection"
        );
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(s.composer.read(cx).text(), "你好世界测试");

        // 3. IME calls replace_and_mark_text_in_range(Some(range), "") to delete selection
        s.composer.update(cx, |c, _| {
            c.editor
                .set_selection_range(&mut c.ime_machine, "你好世界".len(), "你好世界测试".len());
        });
        s.update_ime_marked_text_in_utf16_range(Some(4..6), "", cx);
        assert_eq!(
            s.composer.read(cx).text(),
            "你好世界",
            "IME replace_and_mark_text_in_range(Some(range), \"\") must delete selection"
        );

        // 4. Active composition commit with explicit marked UTF-16 range must NOT corrupt trailing text
        s.composer.update(cx, |c, _| {
            c.set_text("A B");
            c.ime_machine.cursor_index = 1;
            c.editor.selection_anchor = None;
            c.ime_machine.on_ime_update("nihao", 5);
        });
        s.commit_replace_text_in_utf16_range(Some(1..6), "你好", cx);
        assert_eq!(
            s.composer.read(cx).text(),
            "A你好 B",
            "Committing marked range must replace only preedit and preserve trailing text"
        );

        // 5. Delete key (both lowercase/uppercase), Option+Delete word forward, and Cmd+Delete on selection
        s.composer.update(cx, |c, _| {
            c.set_text("hello world 测试");
            c.begin_text_selection("hello ".len(), 1, false);
            assert!(c.update_text_selection_drag("hello world".len()));
            // Intentionally do NOT call finish_text_selection_drag to verify Delete clears drag state too
        });
        assert!(s.handle_non_char_key_with_alt("Delete", false, false, cx));
        assert_eq!(s.composer.read(cx).text(), "hello  测试");

        s.composer.update(cx, |c, _| {
            c.set_text("alpha beta gamma");
            c.ime_machine.cursor_index = 0;
            c.editor.selection_anchor = None;
        });
        assert!(s.handle_non_char_key_with_alt("delete", false, true, cx));
        assert_eq!(s.composer.read(cx).text(), " beta gamma");

        s.composer.update(cx, |c, _| {
            c.editor.select_all(&mut c.ime_machine);
        });
        assert!(s.handle_shortcut_key("delete", false, cx));
        assert_eq!(s.composer.read(cx).text(), "");

        // 6. SidePanel Markdown Page editor honors IME empty-string range deletion too
        s.composer.update(cx, |c, _| c.is_input_focused = false);
        let tab_id = s
            .bot_fusion
            .side_panel
            .open_custom_tab(WorkspaceCustomTabKind::Page, true, String::new());
        s.bot_fusion.side_panel.custom_tab_editor_focused = true;
        if let Some(tab) = s
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter_mut()
            .find(|t| t.id == tab_id)
        {
            tab.body = "法布施文档测试".to_string();
            tab.doc_editor.selection_anchor = Some("法布施".len());
            tab.doc_editor.cursor_index = "法布施文档".len();
        }
        s.commit_replace_text_in_utf16_range(Some(3..5), "", cx);
        let body_after = s
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.body.clone())
            .unwrap_or_default();
        assert_eq!(
            body_after, "法布施测试",
            "SidePanel Page editor must delete selected UTF-16 range on IME empty replacement"
        );
    });
}

#[test]
fn test_webpage_focus_never_jumps_shortcuts_to_composer_and_composer_reclaims_delete() {
    run_in_headless_subprocess(
        "test_webpage_focus_never_jumps_shortcuts_to_composer_and_composer_reclaims_delete",
    );
}

fn body_webpage_focus_never_jumps_shortcuts_to_composer_and_composer_reclaims_delete(cx: &mut App) {
    use gpui_telegram_desktop::components::bots::bot_attach_web_view::MiniAppPresentationMode;
    use gpui_telegram_desktop::views::openbot::side_panel::SidePanelPaneKind;
    use gpui_telegram_desktop::views::app_shell::shell_floating_tabs::SidePanelMiniAppTab;

    let shell = new_test_shell(true, cx);

    // Scenario A: Embedded SidePanel MiniApp holds native keyboard focus ->
    // NO shortcut (Cmd+A/V/X/Z/Backspace/Delete/Left/Right/U/D/L) may jump focus to Composer
    // or mutate Composer text / app theme / app language!
    let side_wv = shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.stage.update(cx, |st, _| {
            st.active_chat_id = Some(42);
            st.show_bot_start_bar = false;
        });
        s.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            c.set_text("保持不变的聊天草稿");
            ccx.notify();
        });
        let wv = s.spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
        wv.update(cx, |w, _| {
            w.is_open = true;
            w.disclaimer_accepted = true;
            w.is_loading = false;
            w.is_floating_pip = false;
        });
        let inst_id = s.bot_fusion.side_panel.alloc_miniapp_instance_id();
        s.bot_fusion.side_panel.open_miniapp_tab(SidePanelMiniAppTab {
            instance_id: inst_id,
            bot_username: "fabushi_bot".to_string(),
            short_name: "web_form".to_string(),
            app_title: "网页表单".to_string(),
            url: "https://example.com/form".to_string(),
            app_id: None,
            source_chat_id: Some(42),
            webview: wv.clone(),
        });
        wv
    });

    // Claim native keyboard focus in the embedded webpage MiniApp
    side_wv.update(cx, |w, wcx| {
        w.pending_native_focus_claim = true;
        wcx.notify();
    });

    shell.update(cx, |s, cx| {
        assert!(!s.composer.read(cx).is_input_focused);
        assert!(
            s.is_embedded_webview_or_browser_owning_keyboard(cx),
            "Focused embedded webpage MiniApp must own keyboard"
        );
        let initial_theme = s.theme_state.theme_mode;
        let initial_lang = s.active_lang_id().to_string();

        for (key, shift) in [
            ("a", false),
            ("v", false),
            ("x", false),
            ("z", false),
            ("z", true),
            ("backspace", false),
            ("delete", false),
            ("left", false),
            ("right", true),
            ("u", false),
            ("d", false),
            ("l", false),
        ] {
            assert!(
                s.handle_shortcut_key(key, shift, cx),
                "Shortcut Cmd+{key} should be absorbed without leaking while webpage owns focus"
            );
            assert!(
                !s.composer.read(cx).is_input_focused,
                "Cmd+{key} in webpage input MUST NOT jump focus to chat Composer!"
            );
            assert_eq!(
                s.composer.read(cx).text(),
                "保持不变的聊天草稿",
                "Cmd+{key} in webpage input MUST NOT mutate chat Composer text!"
            );
        }
        assert_eq!(
            s.theme_state.theme_mode, initial_theme,
            "Cmd+D in webpage input must not toggle app theme"
        );
        assert_eq!(
            s.active_lang_id(),
            initial_lang,
            "Cmd+L in webpage input must not toggle app language"
        );
    });

    // Scenario B: Side Panel Browser holds surface focus -> shortcuts stay absorbed;
    // then clicking back into Chat Composer IMMEDIATELY releases browser focus and Backspace/Delete deletes selection!
    shell.update(cx, |s, cx| {
        s.yield_embedded_miniapp_focus_to_host("switch_to_browser", cx);
        s.bot_fusion.side_panel.state.open = true;
        s.bot_fusion.side_panel.active_miniapp_tab_id = None;
        s.bot_fusion.side_panel.active_custom_tab_id = None;
        s.bot_fusion.side_panel.active_top_tab = Some(SidePanelPaneKind::Browser);
        s.bot_fusion.side_panel.full_view_showing_bot = false;
        s.bot_fusion.side_panel.browser_address_focused = false;
        s.composer.update(cx, |c, _| {
            c.is_input_focused = false;
            c.set_text("选中这一段准备删除");
        });
        s.bot_browser.last_rendered_cdp_surface_focused = true;

        assert!(
            s.is_embedded_webview_or_browser_owning_keyboard(cx),
            "Focused side-panel browser surface must own keyboard while Composer is blurred"
        );
        assert!(s.handle_shortcut_key("a", false, cx));
        assert!(
            !s.composer.read(cx).is_input_focused,
            "Cmd+A inside side-panel browser MUST NOT focus chat Composer"
        );
        assert!(s.handle_shortcut_key("backspace", false, cx));
        assert_eq!(
            s.composer.read(cx).text(),
            "选中这一段准备删除",
            "Cmd+Backspace inside side-panel browser MUST NOT delete chat Composer text"
        );

        // User clicks back into Chat Composer and drags to select "这一段"
        s.composer.update(cx, |c, ccx| {
            c.begin_text_selection("选中".len(), 1, false);
            assert!(c.update_text_selection_drag("选中这一段".len()));
            c.finish_text_selection_drag();
            ccx.notify();
        });
        assert!(
            s.has_active_chats_inline_text_input(cx),
            "Clicking Chat Composer must immediately mark Chats inline text input active"
        );
        assert!(
            !s.is_embedded_webview_or_browser_owning_keyboard(cx),
            "Side-panel browser must immediately yield keyboard ownership when Composer is focused"
        );
        assert!(s.handle_non_char_key_with_alt("backspace", false, false, cx));
        assert_eq!(
            s.composer.read(cx).text(),
            "选中准备删除",
            "Pressing Backspace after selecting text in Composer must immediately delete selection"
        );
    });
}

#[test]
fn test_browser_dock_unified_select_all_drag_multiline_and_tuck_avatar() {
    run_in_headless_subprocess(
        "test_browser_dock_unified_select_all_drag_multiline_and_tuck_avatar",
    );
}

fn body_browser_dock_unified_select_all_drag_multiline_and_tuck_avatar(cx: &mut App) {
    use gpui_telegram_desktop::components::ui::{
        unified_input_begin_mouse_selection, unified_input_finish_mouse_selection,
        unified_input_selected_text, unified_input_update_mouse_selection,
    };
    use gpui_telegram_desktop::views::browser::ActiveBrowserInput;

    let shell = new_test_shell(true, cx);
    let bw = shell.update(cx, |s, cx| s.open_browser_full_view_for_tab(None, cx));

    // Focus BrowserDockInput and verify multiline Shift+Enter, Cmd+A select-all,
    // mouse drag selection, double-click word selection, Copy/Cut/Undo/Redo, and tucking.
    shell.update(cx, |s, cx| {
        assert_eq!(s.active_panel, ActiveWorkspacePanel::Browser);
        bw.update(cx, |w, wcx| {
            w.set_active_input(ActiveBrowserInput::BrowserDockInput, None, wcx);
        });

        // 1. Long multiline text with Shift+Enter newline
        s.insert_committed_text("你开6个子代理，6.3 Astral Ultra做3D动画", cx);
        assert!(
            s.handle_non_char_key_with_alt("enter", true, false, cx),
            "Shift+Enter in BrowserDockInput must insert newline instead of submitting"
        );
        s.insert_committed_text("第二行补充要求：画面达到电影院级别并收集权威资料", cx);
        let expected_multiline =
            "你开6个子代理，6.3 Astral Ultra做3D动画\n第二行补充要求：画面达到电影院级别并收集权威资料";
        assert_eq!(bw.read(cx).dock.draft, expected_multiline);

        // 2. Cmd+A selects ALL text without wiping it, and subsequent typing replaces selection
        assert!(s.handle_shortcut_key("a", false, cx));
        assert_eq!(bw.read(cx).dock.draft, expected_multiline);
        assert_eq!(
            unified_input_selected_text(cx, ImeAnchorKey::BrowserInput, &bw.read(cx).dock.draft)
                .as_deref(),
            Some(expected_multiline)
        );
        s.insert_committed_text("全新任务提示词", cx);
        assert_eq!(bw.read(cx).dock.draft, "全新任务提示词");

        // Cmd+Z restores previous long multiline prompt, Cmd+Shift+Z redoes
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(bw.read(cx).dock.draft, expected_multiline);
        assert!(s.handle_shortcut_key("z", true, cx));
        assert_eq!(bw.read(cx).dock.draft, "全新任务提示词");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(bw.read(cx).dock.draft, expected_multiline);

        // 3. Partial mouse drag selection (right-to-left & left-to-right) + Cut/Undo/Backspace
        let draft = bw.read(cx).dock.draft.clone();
        let start = "你开6个子代理，".len();
        let end = "你开6个子代理，6.3 Astral Ultra".len();
        unified_input_begin_mouse_selection(
            cx,
            ImeAnchorKey::BrowserInput,
            &draft,
            start,
            1,
            false,
            true,
        );
        assert!(unified_input_update_mouse_selection(
            cx,
            ImeAnchorKey::BrowserInput,
            &draft,
            end,
            true,
        ));
        unified_input_finish_mouse_selection(cx, ImeAnchorKey::BrowserInput);
        assert_eq!(
            unified_input_selected_text(cx, ImeAnchorKey::BrowserInput, &draft).as_deref(),
            Some("6.3 Astral Ultra")
        );

        assert!(s.handle_shortcut_key("x", false, cx));
        assert_eq!(
            bw.read(cx).dock.draft,
            "你开6个子代理，做3D动画\n第二行补充要求：画面达到电影院级别并收集权威资料"
        );
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(bw.read(cx).dock.draft, expected_multiline);

        // Double-click word selection selects "Astral" and Backspace deletes only that word
        let astral_pos = "你开6个子代理，6.3 Ast".len();
        unified_input_begin_mouse_selection(
            cx,
            ImeAnchorKey::BrowserInput,
            &draft,
            astral_pos,
            2,
            false,
            true,
        );
        unified_input_finish_mouse_selection(cx, ImeAnchorKey::BrowserInput);
        assert_eq!(
            unified_input_selected_text(cx, ImeAnchorKey::BrowserInput, &draft).as_deref(),
            Some("Astral")
        );
        assert!(s.handle_non_char_key_with_alt("backspace", false, false, cx));
        assert_eq!(
            bw.read(cx).dock.draft,
            "你开6个子代理，6.3  Ultra做3D动画\n第二行补充要求：画面达到电影院级别并收集权威资料"
        );

        // 4. Tucking shrinks BrowserDock into compact bottom-right live Bot Avatar;
        // clicking/untucking expands and refocuses BrowserDockInput cleanly.
        assert!(!bw.read(cx).dock.tucked);
        bw.update(cx, |w, wcx| w.toggle_dock_tucked(wcx));
        assert!(bw.read(cx).dock.tucked);
        bw.update(cx, |w, wcx| w.toggle_dock_tucked(wcx));
        assert!(!bw.read(cx).dock.tucked);
        assert_eq!(bw.read(cx).active_input, ActiveBrowserInput::BrowserDockInput);
    });
}

#[test]
fn test_unified_editing_parity_across_desktop_inputs() {
    run_in_headless_subprocess("test_unified_editing_parity_across_desktop_inputs");
}

fn body_unified_editing_parity_across_desktop_inputs(cx: &mut App) {
    use gpui::{ClipboardItem, KeyDownEvent, Keystroke, Modifiers};
    use gpui_telegram_desktop::components::ui::{
        unified_input_begin_mouse_selection, unified_input_finish_mouse_selection,
        unified_input_selected_text, unified_input_update_mouse_selection,
    };
    use gpui_telegram_desktop::theme::TdesktopThemePalette;
    use gpui_telegram_desktop::views::browser::ActiveBrowserInput;
    use gpui_telegram_desktop::views::openbot::channel_editor::ChannelCreateDialogModal;
    use gpui_telegram_desktop::views::openbot::side_panel::SidePanelPaneKind;
    use gpui_telegram_desktop::views::sidebar::global_search_modal::GlobalSearchModal;

    fn make_key_event(key: &str, cmd: bool, shift: bool) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers {
                    platform: cmd,
                    shift,
                    ..Modifiers::default()
                },
                key: key.to_string(),
                key_char: None,
            },
            is_held: false,
        }
    }

    let shell = new_test_shell(true, cx);
    shell.update(cx, |s, cx| {
        // 1. BrowserWorkspace AddressBar: Cmd+A, partial drag replace, Undo
        let bw = s.open_browser_full_view_for_tab(None, cx);
        bw.update(cx, |w, wcx| {
            w.set_active_input(ActiveBrowserInput::AddressBar, None, wcx);
            w.url_input = "https://fabushi.ai/docs".to_string();
        });
        assert!(s.handle_shortcut_key("a", false, cx));
        assert_eq!(
            unified_input_selected_text(cx, ImeAnchorKey::BrowserInput, "https://fabushi.ai/docs")
                .as_deref(),
            Some("https://fabushi.ai/docs")
        );
        s.insert_committed_text("https://chatgpt.com/dots", cx);
        assert_eq!(bw.read(cx).url_input, "https://chatgpt.com/dots");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(bw.read(cx).url_input, "https://fabushi.ai/docs");

        // 2. SidebarSearch: partial drag selection + replace + Undo
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.sidebar.update(cx, |sb, _| {
            sb.focus_search();
            sb.set_search_query("法布施全部会话");
        });
        let sb_text = s.sidebar.read(cx).search_query.clone();
        unified_input_begin_mouse_selection(
            cx,
            ImeAnchorKey::SidebarSearch,
            &sb_text,
            "法布施".len(),
            1,
            false,
            false,
        );
        unified_input_update_mouse_selection(
            cx,
            ImeAnchorKey::SidebarSearch,
            &sb_text,
            "法布施全部".len(),
            false,
        );
        unified_input_finish_mouse_selection(cx, ImeAnchorKey::SidebarSearch);
        s.insert_committed_text("机器人", cx);
        assert_eq!(s.sidebar.read(cx).search_query, "法布施机器人会话");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(s.sidebar.read(cx).search_query, "法布施全部会话");
        s.sidebar.update(cx, |sb, _| sb.search_focused = false);

        // 3. StageSearch: Cmd+A + replace + Undo
        s.stage.update(cx, |st, _| {
            st.search_open = true;
            st.search_query = "历史记录关键词".to_string();
        });
        assert!(s.handle_shortcut_key("a", false, cx));
        s.insert_committed_text("新搜索词", cx);
        assert_eq!(s.stage.read(cx).search_query, "新搜索词");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(s.stage.read(cx).search_query, "历史记录关键词");
        s.stage.update(cx, |st, _| st.search_open = false);

        // 4. SidePanelBrowserAddress: Cmd+A + partial drag delete + Undo
        s.open_unified_side_panel_pane(SidePanelPaneKind::Browser, cx);
        s.bot_fusion.side_panel.browser_address_focused = true;
        s.bot_fusion.side_panel.browser_url_draft = "https://google.com/search".to_string();
        assert!(s.handle_shortcut_key("a", false, cx));
        assert_eq!(
            unified_input_selected_text(
                cx,
                ImeAnchorKey::BrowserInput,
                &s.bot_fusion.side_panel.browser_url_draft,
            )
            .as_deref(),
            Some("https://google.com/search")
        );
        assert!(s.handle_non_char_key_with_alt("backspace", false, false, cx));
        assert_eq!(s.bot_fusion.side_panel.browser_url_draft, "");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(
            s.bot_fusion.side_panel.browser_url_draft,
            "https://google.com/search"
        );
        s.bot_fusion.side_panel.browser_address_focused = false;

        // 5. SettingsNavSearch: Cmd+A + replace + Undo
        s.active_panel = ActiveWorkspacePanel::Settings;
        s.settings_router.update(cx, |sr, _| {
            sr.is_open = true;
            sr.nav_search_focused = true;
            sr.nav_search_query = "外观主题".to_string();
        });
        assert!(s.handle_shortcut_key("a", false, cx));
        s.insert_committed_text("快捷键", cx);
        assert_eq!(s.settings_router.read(cx).nav_search_query, "快捷键");
        assert!(s.handle_shortcut_key("z", false, cx));
        assert_eq!(s.settings_router.read(cx).nav_search_query, "外观主题");
        s.settings_router.update(cx, |sr, _| {
            sr.is_open = false;
            sr.nav_search_focused = false;
        });

        // 6. PasscodeLock (masked): Cmd+A works, but Cmd+C/Cmd+X NEVER leak password to clipboard
        cx.write_to_clipboard(ClipboardItem::new_string("sentinel_clip".to_string()));
        s.overlays.is_passcode_locked = true;
        s.overlays.passcode_unlock_input = "987654".to_string();
        assert!(s.handle_shortcut_key("a", false, cx));
        assert!(s.handle_shortcut_key("c", false, cx));
        if let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text()) {
            assert_eq!(
                clip, "sentinel_clip",
                "Masked passcode input must never leak secret text to clipboard on Cmd+C"
            );
        }
        assert!(s.handle_non_char_key_with_alt("backspace", false, false, cx));
        assert_eq!(s.overlays.passcode_unlock_input, "");
        s.overlays.is_passcode_locked = false;
    });

    let palette = TdesktopThemePalette::build_openbot(
        gpui_telegram_desktop::theme::TdesktopThemeMode::Night,
        0x3390ec,
        14,
        14,
    );

    // 7. Standalone GlobalSearchModal: Cmd+A + replace + Undo
    let gsm = cx.new(|cx| GlobalSearchModal::new(palette.clone(), "zh", cx));
    gsm.update(cx, |m, mcx| {
        m.insert_committed_text("全局搜索测试", mcx);
        assert_eq!(m.state.query, "全局搜索测试");
        m.handle_key_down(&make_key_event("a", true, false), mcx);
        assert_eq!(m.state.query, "全局搜索测试");
        m.insert_committed_text("已替换", mcx);
        assert_eq!(m.state.query, "已替换");
        m.handle_key_down(&make_key_event("z", true, false), mcx);
        assert_eq!(m.state.query, "全局搜索测试");
    });

    // 8. Standalone ChannelCreateDialogModal: Cmd+A + replace + Undo
    let ccm = cx.new(|cx| ChannelCreateDialogModal::new(Vec::new(), palette, "zh", cx));
    ccm.update(cx, |m, mcx| {
        m.insert_committed_text("法布施工作组", mcx);
        assert_eq!(m.name, "法布施工作组");
        m.handle_key_down(&make_key_event("a", true, false), mcx);
        assert_eq!(m.name, "法布施工作组");
        m.insert_committed_text("研发协同频道", mcx);
        assert_eq!(m.name, "研发协同频道");
        m.handle_key_down(&make_key_event("z", true, false), mcx);
        assert_eq!(m.name, "法布施工作组");
    });
}

#[test]
fn test_chat_link_opens_in_side_panel_browser_reuses_tab_and_return_to_chat_preserves_page() {
    run_in_headless_subprocess(
        "test_chat_link_opens_in_side_panel_browser_reuses_tab_and_return_to_chat_preserves_page",
    );
}

fn body_chat_link_opens_in_side_panel_browser_reuses_tab_and_return_to_chat_preserves_page(
    cx: &mut App,
) {
    use gpui_telegram_desktop::views::openbot::side_panel::SidePanelPaneKind;
    use gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto;

    let shell = new_test_shell(true, cx);
    shell.update(cx, |s, cx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        let chat_id = 777u64;
        s.stage.update(cx, |st, _| {
            st.active_chat_id = Some(chat_id);
            st.chat_title = "openai".to_string();
            st.chat_avatar_initials = "OA".to_string();
            st.active_fabushi_bot = Some(FabushiBotSummaryDto {
                agent_id: "bot_openai_live".to_string(),
                display_name: "openai".to_string(),
                avatar_shape: "prism:mochi".to_string(),
                avatar_color: "amber".to_string(),
                ..FabushiBotSummaryDto::default()
            });
        });

        // 1. Live avatar metadata matches outside Prism 3D / Candy Vinyl bot avatar 1:1
        let owner = s.active_browser_dock_owner(cx);
        assert_eq!(owner.name, "openai");
        assert_eq!(owner.avatar_seed, "bot_openai_live");
        assert_eq!(owner.raw_avatar_shape, "prism:mochi");
        assert_eq!(owner.raw_avatar_color, "amber");
        assert!(owner.is_bot);
        assert_eq!(owner.chat_id, chat_id);

        // 2. Start with chat's side-panel browser open on its default Google tab
        s.open_unified_side_panel_pane(SidePanelPaneKind::Browser, cx);
        let initial_tab_count = s.bot_fusion.side_panel.browser_tab_ids.len();
        assert_eq!(initial_tab_count, 1);
        let initial_google_tid = s.bot_fusion.side_panel.browser_tab_ids[0].clone();

        // 3. Clicking a link in a bot reply stays in Chats, opens directly inside the bot's right
        // side-panel browser, registers ownership, and activates the page immediately.
        let dot_url = "https://chatgpt.com/dots/7903558e3b018854059b";
        s.open_url_in_builtin_browser(dot_url, cx);
        assert_eq!(
            s.active_panel,
            ActiveWorkspacePanel::Chats,
            "Clicking a bot reply link from Chats must open inside the right side-panel browser, not hijack into standalone Browser panel"
        );
        assert!(s.bot_fusion.side_panel.state.open);
        assert_eq!(
            s.bot_fusion.side_panel.active_top_tab,
            Some(SidePanelPaneKind::Browser)
        );
        assert_eq!(
            s.bot_fusion.side_panel.browser_tab_ids.len(),
            2,
            "Opened link tab must be registered in the active chat's right side-panel tab list"
        );
        assert!(
            s.bot_fusion.side_panel.browser_page_tabs_shown,
            "Page tab strip must be shown once the chat has multiple browser tabs"
        );
        let dot_tid = s
            .bot_fusion
            .side_panel
            .active_browser_tab_id
            .clone()
            .expect("active side-panel browser tab id must be set");
        assert_ne!(dot_tid, initial_google_tid);
        let bw = s.browser_workspace.clone().expect("browser workspace initialized");
        assert_eq!(
            bw.read(cx).session.active_tab().map(|t| t.url.as_str()),
            Some(dot_url)
        );

        // 4. Clicking the exact same bot reply link again reuses the live tab with zero duplicates
        let total_tabs_before = bw.read(cx).session.tabs.len();
        s.open_url_in_builtin_browser(dot_url, cx);
        assert_eq!(
            bw.read(cx).session.tabs.len(),
            total_tabs_before,
            "Clicking an already-open bot reply link must reuse the existing tab instead of spawning duplicates"
        );
        assert_eq!(
            s.bot_fusion.side_panel.browser_tab_ids.len(),
            2
        );
        assert_eq!(
            s.bot_fusion.side_panel.active_browser_tab_id.as_deref(),
            Some(dot_tid.as_str())
        );

        // 5. Entering fullscreen preserves the active dot tab, and creating/navigating a new page in
        // fullscreen + clicking "返回聊天" adopts it into the chat's right sidebar (never snaps back to Google!)
        let _ = s.open_browser_full_view_for_tab(None, cx);
        assert_eq!(s.active_panel, ActiveWorkspacePanel::Browser);
        assert_eq!(
            bw.read(cx).session.active_tab().map(|t| t.url.as_str()),
            Some(dot_url)
        );
        assert_eq!(bw.read(cx).dock.active_agent.raw_avatar_shape, "prism:mochi");
        assert_eq!(bw.read(cx).dock.active_agent.raw_avatar_color, "amber");

        let fs_url = "https://example.com/dot-fullscreen";
        let fs_tid = bw.update(cx, |w, wcx| {
            w.open_new_tab(Some(fs_url), None, false, None, wcx)
                .expect("open new tab in fullscreen")
        });
        assert_eq!(
            bw.read(cx).session.active_tab().map(|t| t.url.as_str()),
            Some(fs_url)
        );

        s.return_from_browser_to_chat(true, cx);
        assert_eq!(s.active_panel, ActiveWorkspacePanel::Chats);
        assert!(s.bot_fusion.side_panel.state.open);
        assert_eq!(
            s.bot_fusion.side_panel.active_top_tab,
            Some(SidePanelPaneKind::Browser)
        );
        assert!(
            s.bot_fusion
                .side_panel
                .browser_tab_ids
                .contains(&fs_tid),
            "Fullscreen active tab must be adopted into active chat's right side-panel tabs on Return to Chat"
        );
        assert_eq!(
            s.bot_fusion.side_panel.active_browser_tab_id.as_deref(),
            Some(fs_tid.as_str()),
            "Return to Chat must stay on the active fullscreen page instead of snapping back to Google"
        );
        assert_eq!(
            bw.read(cx).session.active_tab().map(|t| t.url.as_str()),
            Some(fs_url)
        );
    });
}

#[test]
fn test_cef_surface_cjk_ime_preedit_commit_and_anchor() {
    run_in_headless_subprocess("test_cef_surface_cjk_ime_preedit_commit_and_anchor");
}

fn body_cef_surface_cjk_ime_preedit_commit_and_anchor(cx: &mut App) {
    use bot_browser::CefEngineHost;
    use gpui_telegram_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette};
    use gpui_telegram_desktop::views::browser::engine_surface::CefEngineSurface;

    let tmp = TempDir::new().expect("tempdir");
    let host = CefEngineHost::new(tmp.path());
    let tab_a = host.open_tab("https://chatgpt.com/", false, false);
    let tab_b = host.open_tab("https://example.com/", false, false);
    let palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3b82f6, 14, 10);

    let surface = cx.new(|scx| {
        CefEngineSurface::new(
            Arc::clone(&host),
            tab_a,
            None,
            palette,
            "zh-CN".to_string(),
            scx,
        )
    });

    surface.update(cx, |surface, cx| {
        // 1. Pinyin composition with mid-preedit UTF-16 selection
        surface.ime_replace_and_mark_text_in_range("ni'hao", Some(2..2), cx);
        assert_eq!(surface.ime_marked_text_range(), Some(0..6));
        assert_eq!(
            surface.ime_selected_text_range().map(|s| s.range),
            Some(2..2),
            "mid-preedit caret selection must be preserved for OS IME"
        );
        assert_eq!(
            surface.ime_text_for_range(0..6).as_deref(),
            Some("ni'hao")
        );

        // 2. Confirm Chinese candidate -> clears marked range & selection
        surface.ime_replace_text_in_range("你好", cx);
        assert_eq!(surface.ime_marked_text_range(), None);
        assert_eq!(
            surface.ime_selected_text_range().map(|s| s.range),
            Some(0..0)
        );

        // 3. Direct CJK punctuation without prior preedit & plain ASCII typing both leave clean state
        surface.ime_replace_text_in_range("，", cx);
        assert_eq!(surface.ime_marked_text_range(), None);
        surface.ime_replace_text_in_range("a", cx);
        assert_eq!(surface.ime_marked_text_range(), None);

        // 4. Empty marked text cancels ongoing composition
        surface.ime_replace_and_mark_text_in_range("zhongwen", None, cx);
        assert_eq!(surface.ime_marked_text_range(), Some(0..8));
        surface.ime_replace_and_mark_text_in_range("", None, cx);
        assert_eq!(surface.ime_marked_text_range(), None);

        // 5. unmark_text commits active preedit and clears marked range
        surface.ime_replace_and_mark_text_in_range("测试", None, cx);
        assert_eq!(surface.ime_marked_text_range(), Some(0..2));
        surface.ime_unmark_text(cx);
        assert_eq!(surface.ime_marked_text_range(), None);

        // 6. Switching tabs clears lingering preedit so stale composition cannot bleed across tabs
        surface.ime_replace_and_mark_text_in_range("fanyi", Some(3..3), cx);
        assert_eq!(surface.ime_marked_text_range(), Some(0..5));
        surface.set_tab_id(tab_b, cx);
        assert_eq!(surface.ime_marked_text_range(), None);
        assert_eq!(
            surface.ime_selected_text_range().map(|s| s.range),
            Some(0..0)
        );

        // 7. Switching to non-interactive AI-watching mode clears active IME composition
        surface.ime_replace_and_mark_text_in_range("shuru", Some(2..5), cx);
        assert_eq!(surface.ime_marked_text_range(), Some(0..5));
        surface.set_interactive_enabled(false);
        assert_eq!(surface.ime_marked_text_range(), None);
        assert_eq!(
            surface.ime_selected_text_range().map(|s| s.range),
            Some(0..0)
        );

        // 8. Candidate anchor stays clamped inside the browser viewport rect
        let viewport = Bounds::new(point(px(600.0), px(80.0)), size(px(400.0), px(700.0)));
        let anchor = surface.ime_bounds_for_range(viewport);
        assert!(f32::from(anchor.origin.x) >= 608.0 && f32::from(anchor.origin.x) <= 976.0);
        assert!(f32::from(anchor.origin.y) >= 88.0 && f32::from(anchor.origin.y) <= 752.0);
    });
}



