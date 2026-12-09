//! Headless GPUI integration tests for Guest-First Main App Entry and Floating Login Modal:
//! 1. Cold startup enters the main workspace directly (`!is_authenticated`, `!login_modal_open`,
//!    no auto-login, no connecting banner spam, all chrome views synced to guest state).
//! 2. `require_auth_or_prompt_login` returns `false`, opens floating login modal with localized
//!    title/subtitle, reports `has_browser_visual_occlusion_overlay() == true`, keeps `!is_authenticated`.
//! 3. `AuthWizardEvent::ServerUrlApplied` while the modal is open preserves the open login modal
//!    instead of silently tearing it down.
//! 4. `close_login_modal` dismisses the modal, clears title/subtitle, cancels active QR polls by
//!    bumping `alipay_poll_generation` and `qr_pair_poll_generation`, and restores non-occluded state.
//! 5. `open_billing_center` while unauthenticated prompts the floating login modal instead of
//!    navigating into unauthenticated Billing.
//! 6. `apply_authenticated_session` closes the modal, sets `is_authenticated == true`, syncs all
//!    chrome + community views, and lets `require_auth_or_prompt_login` return `true`.
//! 7. `begin_add_account` transitions to `!is_authenticated` AND opens the floating login modal;
//!    `logout` returns cleanly to Guest Mode (`!is_authenticated`, `!login_modal_open`, chrome synced).

use std::sync::Arc;

use gpui::{App, AppContext as _, Application};
use gpui_telegram_client::{AuthResponse, ClientConfig, TelegramClient};
use gpui_telegram_desktop::theme::TelegramAssetSource;
use gpui_telegram_desktop::views::auth::AuthWizardEvent;
use gpui_telegram_desktop::views::settings::sections::BillingCenterTab;
use gpui_telegram_desktop::views::shell::AppShell;

const HEADLESS_ENV: &str = "GPUI_GUEST_LOGIN_MODAL_HEADLESS_TARGET";

fn make_auth(user_id: u64, username: &str, token: &str) -> AuthResponse {
    AuthResponse {
        token: token.to_string(),
        session_id: format!("sid_{username}_{user_id}"),
        user_id,
        username: username.to_string(),
        first_name: Some(format!("{username} Display")),
        created_at: None,
        expires_at: None,
    }
}

fn run_headless_guest_entry_and_login_modal_body(cx: &mut App) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app_root = tmp.path().to_path_buf();
    let server = "http://127.0.0.1:9";
    let mut cfg = ClientConfig::default();
    cfg.server_url = server.to_string();
    cfg.max_reconnect_attempts = 0;

    let init_client = Arc::new(TelegramClient::new(cfg));
    let _rt_guard = init_client.runtime().enter();

    let shell = cx.new(|cx| AppShell::new_with_app_dir(app_root.clone(), init_client.clone(), cx));

    // 1. Cold start: enters Guest Mode directly without auto-login or blocking modal
    {
        let s = shell.read(cx);
        assert!(
            !s.is_authenticated,
            "cold start must not auto-authenticate"
        );
        assert!(
            !s.overlays.login_modal_open,
            "cold start must enter main workspace without opening login modal"
        );
        assert!(
            !s.has_browser_visual_occlusion_overlay(cx),
            "guest startup must not occlude workspace or browser"
        );
        assert!(
            !s.window_runtime.connecting_widget.should_show_banner(),
            "connecting pill must stay hidden in guest mode"
        );
        assert!(!s.apple_sidebar.read(cx).is_authenticated);
        assert!(!s.main_menu_drawer.read(cx).is_authenticated);
        assert!(!s.settings_router.read(cx).is_authenticated);
        assert!(!s.sidebar.read(cx).is_authenticated);
        assert!(!s.stage.read(cx).is_authenticated);
    }

    // 2. Gated action prompts floating login modal with contextual title & subtitle
    shell.update(cx, |s, cx| {
        let allowed = s.require_auth_or_prompt_login(
            "登录后即可发送云端消息",
            "Sign in to send messages",
            cx,
        );
        assert!(!allowed, "require_auth_or_prompt_login must return false for guest");
        assert!(!s.is_authenticated, "prompting login must never auto-authenticate");
        assert!(s.overlays.login_modal_open, "floating login modal must open");
        assert!(s.overlays.login_modal_title.is_some());
        assert!(s.overlays.login_modal_subtitle.is_some());
        assert!(
            s.has_browser_visual_occlusion_overlay(cx),
            "floating login modal must occlude native Browser/Community WebViews"
        );
        let wiz = s.auth_wizard.read(cx);
        assert!(wiz.modal_is_open);
        assert_eq!(wiz.modal_title, s.overlays.login_modal_title);
        assert_eq!(wiz.modal_subtitle, s.overlays.login_modal_subtitle);
    });

    // 3. Updating custom Server URL while modal is open keeps the floating login modal open
    shell.update(cx, |s, cx| {
        let saved_title = s.overlays.login_modal_title.clone();
        s.handle_auth_wizard_event(
            &AuthWizardEvent::ServerUrlApplied("http://127.0.0.1:19".to_string()),
            cx,
        );
        assert!(
            s.overlays.login_modal_open,
            "ServerUrlApplied must preserve open login modal instead of closing it"
        );
        assert_eq!(s.overlays.login_modal_title, saved_title);
        assert!(!s.is_authenticated);
    });

    // 4. Dismissing login modal clears context, un-occludes browser, and cancels active QR polls
    shell.update(cx, |s, cx| {
        let (prev_alipay_gen, prev_pair_gen) = {
            let wiz = s.auth_wizard.read(cx);
            (wiz.alipay_poll_generation, wiz.qr_pair_poll_generation)
        };
        s.close_login_modal(cx);
        assert!(!s.overlays.login_modal_open);
        assert!(s.overlays.login_modal_title.is_none());
        assert!(s.overlays.login_modal_subtitle.is_none());
        assert!(!s.is_authenticated);
        assert!(!s.has_browser_visual_occlusion_overlay(cx));
        let wiz = s.auth_wizard.read(cx);
        assert!(!wiz.modal_is_open);
        assert!(
            wiz.alipay_poll_generation > prev_alipay_gen,
            "close_login_modal must bump alipay_poll_generation to stop background polling"
        );
        assert!(
            wiz.qr_pair_poll_generation > prev_pair_gen,
            "close_login_modal must bump qr_pair_poll_generation to stop background polling"
        );
    });

    // 5. Guest Billing entry gates cleanly behind floating login modal
    shell.update(cx, |s, cx| {
        s.open_billing_center(BillingCenterTab::CreditsAndInvoices, cx);
        assert!(
            s.overlays.login_modal_open,
            "open_billing_center must open login modal for unauthenticated guest"
        );
        assert!(!s.is_authenticated);
    });

    // Ensure Community workspace exists so we verify host_authenticated sync across login/logout
    shell.update(cx, |s, cx| {
        let cw = s.ensure_community_workspace_background(cx);
        assert!(
            !cw.read(cx).host_authenticated,
            "community workspace must start unauthenticated when shell is guest"
        );
    });

    // 6. Completing authentication closes login modal & syncs all chrome + community views
    let auth = make_auth(4242, "guest_tester", "tok_guest_4242");
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(auth, cx);
        assert!(s.is_authenticated);
        assert!(
            !s.overlays.login_modal_open,
            "apply_authenticated_session must close the floating login modal"
        );
        assert!(s.apple_sidebar.read(cx).is_authenticated);
        assert!(s.main_menu_drawer.read(cx).is_authenticated);
        assert!(s.settings_router.read(cx).is_authenticated);
        assert!(s.sidebar.read(cx).is_authenticated);
        assert!(s.stage.read(cx).is_authenticated);
        assert!(
            s.community_workspace
                .as_ref()
                .expect("community workspace present")
                .read(cx)
                .host_authenticated
        );
        assert!(
            s.require_auth_or_prompt_login("不应弹出", "Should not prompt", cx),
            "authenticated user must pass require_auth_or_prompt_login"
        );
        assert!(!s.overlays.login_modal_open);
    });

    // 7. begin_add_account drops to !is_authenticated AND opens the floating login modal
    shell.update(cx, |s, cx| {
        s.begin_add_account(cx);
        assert!(!s.is_authenticated);
        assert!(
            s.overlays.login_modal_open,
            "begin_add_account must open floating login modal"
        );
        assert!(!s.apple_sidebar.read(cx).is_authenticated);
        assert!(!s.main_menu_drawer.read(cx).is_authenticated);
        assert!(!s.settings_router.read(cx).is_authenticated);
        assert!(!s.sidebar.read(cx).is_authenticated);
        assert!(!s.stage.read(cx).is_authenticated);
    });

    // 8. logout returns cleanly to Guest Mode (no trapped login wall, chrome & community synced)
    let auth2 = make_auth(4343, "guest_tester_2", "tok_guest_4343");
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(auth2, cx);
        assert!(s.is_authenticated);
        let cw = s.ensure_community_workspace_background(cx);
        assert!(cw.read(cx).host_authenticated);

        s.logout(cx);
        assert!(!s.is_authenticated);
        assert!(
            !s.overlays.login_modal_open,
            "logout must leave user in Guest Mode without trapping on a login modal"
        );
        assert!(!s.window_runtime.connecting_widget.should_show_banner());
        assert!(!s.apple_sidebar.read(cx).is_authenticated);
        assert!(!s.main_menu_drawer.read(cx).is_authenticated);
        assert!(!s.settings_router.read(cx).is_authenticated);
        assert!(!s.sidebar.read(cx).is_authenticated);
        assert!(!s.stage.read(cx).is_authenticated);
        assert!(
            s.community_workspace
                .as_ref()
                .is_none_or(|cw| !cw.read(cx).host_authenticated)
        );
    });
}

#[test]
fn test_guest_entry_and_floating_login_modal_lifecycle() {
    if std::env::var(HEADLESS_ENV).as_deref() == Ok("guest_login_modal") {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(|cx: &mut App| {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_headless_guest_entry_and_login_modal_body(cx);
                }));
                match res {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                            .unwrap_or("panic");
                        eprintln!("[guest_entry_and_login_modal_tests panic] {msg}");
                        std::process::exit(101);
                    }
                }
            });
    }

    let exe = std::env::current_exe().expect("current test exe");
    let out = std::process::Command::new(exe)
        .arg("--exact")
        .arg("test_guest_entry_and_floating_login_modal_lifecycle")
        .arg("--nocapture")
        .env(HEADLESS_ENV, "guest_login_modal")
        .output()
        .expect("spawn headless subprocess");
    assert!(
        out.status.success(),
        "headless guest entry & floating login modal test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
