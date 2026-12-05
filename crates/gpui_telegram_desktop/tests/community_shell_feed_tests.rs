//! M4 Headless GPUI Integration Tests for F15–F16:
//! Desktop Left-Sidebar Entry Points (All 6), `AppShell` Hosting, Theme/Locale/Teardown,
//! Centralized English + CJK IME (80ms trailing-Enter fence + 3-step Escape),
//! 3/2/1-Column Adaptive Community Workspace, Human/Bot Identity Switcher, Multi-Tab Feed,
//! Algo Tuner, Fused PostCard Interactions, Realtime WS Events & Cross-App Telegram Bridges.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt;
use gpui::{
    App, AppContext, Application, AsyncApp, Entity, Keystroke, WindowBounds, WindowOptions, bounds,
    point, px, size,
};
use gpui_telegram_client::{AuthResponse, ClientConfig, ClientDomainEvent, TelegramClient};
use gpui_telegram_core::types::ChatId;
use gpui_telegram_desktop::theme::{IconName, TelegramAssetSource};
use gpui_telegram_desktop::views::apple_sidebar::AppleSidebarSection;
use gpui_telegram_desktop::views::boxes::modal_types::{ModalActionOutcome, ModalDialogKind};
use gpui_telegram_desktop::views::canonical_composer::BotSlashCommandItem;
use gpui_telegram_desktop::views::chat_sidebar::{
    AddContactKind, DialogDeliveryStatus, DialogItemModel,
};
use gpui_telegram_desktop::views::community::post_card::compact_post_preview_text;
use gpui_telegram_desktop::views::community::shared_widgets::{
    format_badge_count, linkify_community_slugs,
};
use gpui_telegram_desktop::views::community::{
    ActiveCommunityInput, CommunityLayoutMode, CommunityPopover, CommunityRoute,
    CommunityWorkspaceAction, CommunityWorkspaceState, FeedDensity, PollBreakdownMode,
    sanitize_algo_prefs, sanitize_unit_f64,
};
use gpui_telegram_desktop::views::content_hub::{ContentHubInputTarget, ContentHubSection};
use gpui_telegram_desktop::views::nav_rail::{NavDestination, NavFolderItem, NavRail};
use gpui_telegram_desktop::views::shell::{
    ActiveWorkspacePanel, AppShell, nav_destination_for_shortcut_digit,
};
use gpui_telegram_desktop::views::sidebar::gemini_unified_sidebar::UnifiedSidebarAction;
use gpui_telegram_desktop::views::stage::entities_render::RichTextAction;
use gpui_telegram_desktop::views::{MainMenuCommand, TdesktopThemeMode};
use gpui_telegram_proto::community_contracts::{
    ActorFilter, ActorKind, ActorProfileResponse, AlgoPreferencesDto, AlgoPreset,
    CommunityActorDto, CommunityPostDto, CommunitySearchResultDto, CreatePollInputDto,
    CreatePostRequest, EmbeddedPostSummaryDto, EngagementSignalKind, FeedExplanationDto,
    FeedItemDto, FeedSort, FeedTab, LinkPreviewDto, PostFormat, PostMediaAttachmentDto, PostStatus,
    SignalContributionDto, TimeWindow,
};
use gpui_telegram_proto::sync::UpdateEvent;
use tempfile::TempDir;

const CHILD_ENV: &str = "GPUI_COMMUNITY_M4_CHILD";
const CHILD_TARGET_ENV: &str = "GPUI_COMMUNITY_M4_TARGET";
#[cfg(target_os = "macos")]
const CHILD_AFTER_CTORS_ENV: &str = "GPUI_COMMUNITY_M4_AFTER_CTORS";

fn exit_headless_child(code: i32, use_underscore_exit: bool) -> ! {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    if use_underscore_exit {
        #[cfg(unix)]
        unsafe {
            unsafe extern "C" {
                fn _exit(status: i32) -> !;
            }
            _exit(code);
        }
    }
    std::process::exit(code);
}

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

fn dispatch_headless_target(target: &str, use_underscore_exit: bool) -> ! {
    type AsyncBody = fn(AsyncApp) -> Pin<Box<dyn Future<Output = ()> + 'static>>;
    let async_fn: AsyncBody = match target {
        other => {
            eprintln!("unknown community M4 headless gpui test target: {other}");
            exit_headless_child(101, use_underscore_exit);
        }
    };

    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                let t = target_owned.clone();
                cx.spawn(async move |app: &mut AsyncApp| {
                    let app_clone = app.clone();
                    let res = std::panic::AssertUnwindSafe(async_fn(app_clone))
                        .catch_unwind()
                        .await;
                    match res {
                        Ok(()) => exit_headless_child(0, use_underscore_exit),
                        Err(payload) => {
                            let msg = panic_payload_to_string(payload);
                            eprintln!("[community headless child panic] {t}: {msg}");
                            exit_headless_child(101, use_underscore_exit);
                        }
                    }
                })
                .detach();
            });
    }));
    if let Err(payload) = outer {
        let msg = panic_payload_to_string(payload);
        eprintln!("[community headless outer panic] {target}: {msg}");
        exit_headless_child(101, use_underscore_exit);
    }
    eprintln!(
        "[community headless error] {target}: Application::headless().run returned before async test body completed"
    );
    exit_headless_child(102, use_underscore_exit);
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_HEADLESS_MAIN_THREAD_ENTRY: extern "C" fn() = macos_mod_init_headless_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_atexit_headless_entry() {
    if let Ok(target) = std::env::var(CHILD_TARGET_ENV) {
        dispatch_headless_target(&target, true);
    }
}

#[cfg(target_os = "macos")]
extern "C" fn macos_mod_init_headless_entry() {
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        if std::env::var(CHILD_AFTER_CTORS_ENV).as_deref() == Ok("1") {
            unsafe extern "C" {
                fn atexit(func: extern "C" fn()) -> i32;
            }
            unsafe {
                atexit(macos_atexit_headless_entry);
            }
            return;
        }
        if let Ok(target) = std::env::var(CHILD_TARGET_ENV) {
            dispatch_headless_target(&target, false);
        }
    }
}

fn run_in_headless_subprocess(test_fn_name: &str) {
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        dispatch_headless_target(test_fn_name, false);
    }
    let cfg_dir = TempDir::new().expect("create TempDir for GPUI_TELEGRAM_CONFIG_DIR");
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.env(CHILD_ENV, "1")
        .env(CHILD_TARGET_ENV, test_fn_name)
        .env("GPUI_TELEGRAM_CONFIG_DIR", cfg_dir.path())
        .env("GPUI_OFFLINE_TEST", "1");
    #[cfg(target_os = "macos")]
    {
        cmd.env(CHILD_AFTER_CTORS_ENV, "1")
            .arg("--exact")
            .arg("__community_m4_headless_child_noop__");
    }
    #[cfg(not(target_os = "macos"))]
    {
        cmd.arg("--exact").arg(test_fn_name);
    }
    let output = cmd
        .arg("--nocapture")
        .output()
        .expect("spawn community headless gpui child");
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "community headless test `{test_fn_name}` failed (status {:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
            output.status.code()
        );
    }
}

fn test_auth(user_id: u64, username: &str) -> AuthResponse {
    AuthResponse {
        user_id,
        username: username.to_string(),
        session_id: format!("sess-{user_id}"),
        token: format!("test-token-{user_id}"),
        first_name: Some(username.to_string()),
        created_at: None,
        expires_at: None,
    }
}

struct HeadlessShellHost {
    _dir: TempDir,
    client: Arc<TelegramClient>,
    win: Option<gpui::WindowHandle<AppShell>>,
    shell: Entity<AppShell>,
    width: f32,
    height: f32,
}

impl HeadlessShellHost {
    fn draw(&self, app: &mut AsyncApp) {
        if let Some(win) = self.win {
            let _ = app.update_window(win.into(), |_, window, cx| {
                let _ = window.draw(cx);
            });
        } else {
            let w = self.width;
            let h = self.height;
            let _ = self.shell.update(app, |s, cx| {
                s.app.sync_viewport_size(w, h);
                let sb_w = s.apple_sidebar.read(cx).effective_width();
                if let Some(cw) = s.community_workspace.clone() {
                    cw.update(cx, |cw, wcx| {
                        cw.set_host_sidebar_width(sb_w);
                        let _el = cw.render_for_viewport_width(w, wcx);
                    });
                }
            });
        }
    }

    fn key(&self, app: &mut AsyncApp, spec: &str) {
        if let Some(win) = self.win {
            let _ = app.update_window(win.into(), |_, window, cx| {
                let _ = window.dispatch_keystroke(Keystroke::parse(spec).unwrap(), cx);
            });
            return;
        }
        let _ = self.shell.update(app, |s, cx| match spec {
            "escape" => {
                let _ = s.handle_non_char_key("escape", false, cx);
            }
            "cmd-shift-c" => {
                let _ = s.handle_shortcut_key("c", true, cx);
            }
            "cmd-c" => {
                let _ = s.handle_shortcut_key("c", false, cx);
            }
            "cmd-b" => {
                let _ = s.handle_shortcut_key("b", false, cx);
            }
            "cmd-d" => {
                let _ = s.handle_shortcut_key("d", false, cx);
            }
            "cmd-l" => {
                let _ = s.handle_shortcut_key("l", false, cx);
            }
            other => panic!("unsupported headless key spec: {other}"),
        });
    }
}

fn open_authenticated_shell(
    app: &mut AsyncApp,
    width: f32,
    height: f32,
    user_id: u64,
    username: &str,
) -> HeadlessShellHost {
    let dir = TempDir::new().expect("create community test tempdir");
    let cfg = ClientConfig {
        server_url: "http://127.0.0.1:9".to_string(),
        max_reconnect_attempts: 0,
        ..Default::default()
    };
    let client = Arc::new(
        TelegramClient::open_with_dir(cfg, dir.path()).expect("open isolated TelegramClient"),
    );
    client.community().set_force_local(true);
    let auth = test_auth(user_id, username);
    client.set_auth_session(auth.clone());
    // Production local DBs start empty (zero fake data); explicitly seed UI test fixture here.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_700_000_000_000);
    let _ = client
        .community()
        .local_runtime()
        .store()
        .seed_if_empty(now_ms);

    let client_for_win = Arc::clone(&client);
    let auth_for_win = auth.clone();
    let (win, shell) = app
        .update(|cx| {
            let _rt_guard = client_for_win.runtime().enter();
            let skip_macos_ci_window = cfg!(target_os = "macos")
                && (std::env::var("CI").as_deref() == Ok("true")
                    || std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
                    || std::env::var("GPUI_HEADLESS_NO_WINDOW").as_deref() == Ok("1"));
            if skip_macos_ci_window {
                // GitHub Actions macOS Apple Silicon VMs lack a Metal GPU device, causing
                // `gpui::MacWindow::open` -> `MetalRenderer::new` to abort with `exit(1)`.
                // Construct the real `Entity<AppShell>` on `Application::headless()` directly.
                let ent = cx.new(|cx| {
                    let mut shell = AppShell::new_with_client(client_for_win.clone(), cx);
                    shell.apply_authenticated_session(auth_for_win.clone(), cx);
                    shell
                });
                (None, ent)
            } else {
                let opened = cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds(
                            point(px(0.0), px(0.0)),
                            size(px(width), px(height)),
                        ))),
                        focus: true,
                        show: false,
                        ..Default::default()
                    },
                    |_window, cx| {
                        cx.new(|cx| {
                            let mut shell = AppShell::new_with_client(client_for_win.clone(), cx);
                            shell.apply_authenticated_session(auth_for_win.clone(), cx);
                            shell
                        })
                    },
                );
                match opened {
                    Ok(w) => {
                        let ent = w.entity(cx).expect("AppShell entity from window");
                        (Some(w), ent)
                    }
                    Err(err)
                        if cfg!(target_os = "linux")
                            && err.to_string().contains("headless mode") =>
                    {
                        // GPUI 0.2.2's Linux `Application::headless()` uses `HeadlessClient`,
                        // whose `open_window` unconditionally returns this error; on local macOS
                        // it opens a real offscreen window and MUST succeed.
                        let ent = cx.new(|cx| {
                            let mut shell = AppShell::new_with_client(client_for_win.clone(), cx);
                            shell.apply_authenticated_session(auth_for_win.clone(), cx);
                            shell
                        });
                        (None, ent)
                    }
                    Err(err) => {
                        panic!("open headless GPUI window failed unexpectedly: {err:#}");
                    }
                }
            }
        })
        .expect("app update open_authenticated_shell");

    HeadlessShellHost {
        _dir: dir,
        client,
        win,
        shell,
        width,
        height,
    }
}

async fn pump_until(
    app: &mut AsyncApp,
    timeout: Duration,
    mut pred: impl FnMut(&mut App) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if app.update(|cx| pred(cx)).unwrap_or(false) {
            return true;
        }
        app.background_executor()
            .timer(Duration::from_millis(15))
            .await;
    }
    app.update(|cx| pred(cx)).unwrap_or(false)
}

async fn wait_for_community_bootstrap(
    app: &mut AsyncApp,
    cw: &Entity<gpui_telegram_desktop::views::community::CommunityWorkspace>,
) -> bool {
    pump_until(app, Duration::from_secs(5), |cx| {
        let st = &cw.read(cx).state;
        !st.feed_loading
            && !st.feed_items.is_empty()
            && !st.communities.is_empty()
            && st.identities.is_some()
    })
    .await
}

// ============================================================================
// Pure Unit Tests (Fast, No Subprocess Required)
// ============================================================================

#[test]
fn test_community_icons_extra_invariant_and_svg_load() {
    assert_eq!(IconName::ALL.len(), 64, "IconName::ALL MUST remain 64");
    let expected = [
        IconName::CommunityGlobe,
        IconName::UpvoteArrow,
        IconName::DownvoteArrow,
        IconName::Repost,
        IconName::Bookmark,
        IconName::FlameTrending,
        IconName::ShieldMod,
        IconName::SparkleAlgo,
        IconName::CommunityAward,
        IconName::CommunityThread,
    ];
    let source = TelegramAssetSource::new();
    for icon in expected {
        assert!(
            !IconName::ALL.contains(&icon),
            "{icon:?} MUST NOT be in IconName::ALL"
        );
        assert!(
            IconName::EXTRA.contains(&icon),
            "{icon:?} MUST be in IconName::EXTRA"
        );
        let bytes = gpui::AssetSource::load(&source, icon.path())
            .expect("asset source load")
            .unwrap_or_else(|| panic!("missing SVG bytes for {}", icon.path()));
        let svg_text = std::str::from_utf8(&bytes).expect("valid utf8 svg");
        assert!(svg_text.contains("<svg"), "invalid svg for {}", icon.path());
        assert!(
            svg_text.contains("viewBox=\"0 0 24 24\""),
            "expected 24x24 viewBox for {}",
            icon.path()
        );
        assert!(
            svg_text.contains("currentColor"),
            "expected currentColor in {}",
            icon.path()
        );
    }
}

#[test]
fn test_nav_rail_community_entry_badges_and_shortcut_digits() {
    let mut rail = NavRail::new();
    assert_eq!(rail.items.len(), 13);
    let comm_item = rail
        .items
        .iter()
        .find(|i| i.destination == NavDestination::Community)
        .expect("NavDestination::Community item present");
    assert_eq!(comm_item.unread_badge, 0);
    assert_eq!(
        NavDestination::Community.icon_name(),
        IconName::CommunityGlobe
    );
    assert_eq!(NavDestination::Community.localized_label("zh-CN"), "社区");
    assert_eq!(NavDestination::Community.localized_label("en"), "Community");

    rail.set_unread(NavDestination::Community, 42);
    assert_eq!(
        rail.items
            .iter()
            .find(|i| i.destination == NavDestination::Community)
            .unwrap()
            .unread_badge,
        42
    );
    rail.set_unread(NavDestination::Community, 1200);
    assert_eq!(format_badge_count(1200), "999+");
    assert_eq!(format_badge_count(42), "42");

    // F15-D4: NavRail::unread_total() MUST saturate at u32::MAX without overflow panic
    rail.set_unread(NavDestination::Chats, 1);
    rail.set_unread(NavDestination::Community, u32::MAX);
    assert_eq!(rail.unread_total(), u32::MAX);

    // Cmd+1..9 and "0" => None MUST remain intact!
    assert_eq!(
        nav_destination_for_shortcut_digit("1"),
        Some(NavDestination::Chats)
    );
    assert_eq!(
        nav_destination_for_shortcut_digit("9"),
        Some(NavDestination::Browser)
    );
    assert_eq!(nav_destination_for_shortcut_digit("0"), None);

    // Responsive layout resolution across all 10 AppShell & standalone breakpoints (C2-D5)
    assert_eq!(
        CommunityLayoutMode::resolve(1440.0, 288.0),
        CommunityLayoutMode::ThreeColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(1440.0, 64.0),
        CommunityLayoutMode::ThreeColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(1040.0, 288.0),
        CommunityLayoutMode::TwoColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(1040.0, 64.0),
        CommunityLayoutMode::TwoColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(820.0, 288.0),
        CommunityLayoutMode::OneColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(820.0, 64.0),
        CommunityLayoutMode::OneColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(640.0, 288.0),
        CommunityLayoutMode::OneColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(1080.0, 0.0),
        CommunityLayoutMode::ThreeColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(780.0, 0.0),
        CommunityLayoutMode::TwoColumn
    );
    assert_eq!(
        CommunityLayoutMode::resolve(779.0, 0.0),
        CommunityLayoutMode::OneColumn
    );

    // c/<slug> linkifier ignores inline/fenced code spans
    let linked = linkify_community_slugs("Visit c/rust_dev and `c/raw_code` plus c/ai-agents!");
    assert!(linked.contains("[c/rust_dev](tg://community/rust_dev)"));
    assert!(linked.contains("`c/raw_code`"));
    assert!(linked.contains("[c/ai-agents](tg://community/ai-agents)"));
}

#[test]
fn test_community_linkify_slugs_commonmark_urls_and_boundaries() {
    // R2-BLOCKER-5 / C2-D1: CommonMark double-backtick, tilde & 4-backtick fences
    assert_eq!(linkify_community_slugs("``c/rust``"), "``c/rust``");
    assert_eq!(linkify_community_slugs("`` `c/rust` ``"), "`` `c/rust` ``");
    assert_eq!(
        linkify_community_slugs("~~~rust\nc/rust\n~~~\nc/ai"),
        "~~~rust\nc/rust\n~~~\n[c/ai](tg://community/ai)"
    );
    assert_eq!(
        linkify_community_slugs("````md\nc/rust\n````\nc/rust"),
        "````md\nc/rust\n````\n[c/rust](tg://community/rust)"
    );

    // Existing Markdown links & bare URLs MUST NOT be corrupted or double-linkified
    assert_eq!(
        linkify_community_slugs("[check c/rust now](https://example.com)"),
        "[check c/rust now](https://example.com)"
    );
    assert_eq!(
        linkify_community_slugs("[community](https://example.com/?sub=c/rust)"),
        "[community](https://example.com/?sub=c/rust)"
    );
    assert_eq!(
        linkify_community_slugs(
            "See https://example.com/?q=c/rust and https://example.com/#c/rust"
        ),
        "See https://example.com/?q=c/rust and https://example.com/#c/rust"
    );
    assert_eq!(
        linkify_community_slugs("Already [c/rust](tg://community/rust) + c/gpui"),
        "Already [c/rust](tg://community/rust) + [c/gpui](tg://community/gpui)"
    );

    // Invalid short/punctuation-only/overlong/path/boundary-violating tokens stay untouched
    for unchanged in [
        "c/a",
        "c/---",
        "c/__",
        "c/foo/bar",
        "a-c/rust",
        "foo.c/rust",
        "user@c/rust",
        "path:c/rust",
        "?q=c/rust",
        "#c/rust",
        "c/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        assert_eq!(
            linkify_community_slugs(unchanged),
            unchanged,
            "negative input must not be linkified: {unchanged}"
        );
    }

    // Positive boundaries: start, parens, comma, CJK, emoji, trailing punctuation
    assert_eq!(
        linkify_community_slugs("(c/rust)"),
        "([c/rust](tg://community/rust))"
    );
    assert_eq!(
        linkify_community_slugs("看c/rust_lang社区"),
        "看[c/rust_lang](tg://community/rust_lang)社区"
    );
    assert_eq!(
        linkify_community_slugs("🔥c/rust_2026🚀"),
        "🔥[c/rust_2026](tg://community/rust_2026)🚀"
    );
    assert_eq!(
        linkify_community_slugs("c/ai_agents."),
        "[c/ai_agents](tg://community/ai_agents)."
    );
    assert_eq!(
        linkify_community_slugs("c/ab,c/rust"),
        "[c/ab](tg://community/ab),[c/rust](tg://community/rust)"
    );
}

#[test]
fn test_community_linkify_r2_c2_d1_stray_backtick_and_crlf_regressions() {
    // 1. Stray single backtick in paragraph 1 MUST NOT bleed across \n\n into paragraph 2 code span
    let p1 = "Don`t worry about it.\n\nVisit c/rust and also ` c/python ` in code.";
    let p1_exp = "Don`t worry about it.\n\nVisit [c/rust](tg://community/rust) and also ` c/python ` in code.";
    assert_eq!(linkify_community_slugs(p1), p1_exp);
    assert_eq!(
        linkify_community_slugs(p1_exp),
        p1_exp,
        "idempotent after linkify"
    );

    // 2. Stray single backtick before line-start fenced code block MUST NOT bypass ``` fence opener
    let p2 = "It`s a typo\n```rust\nlet s = \"` c/rust `\";\n```";
    assert_eq!(linkify_community_slugs(p2), p2);

    // 3. Stray backtick + CRLF blank line (\r\n\r\n) MUST NOT bleed into paragraph 2 code span
    let p3 = "Don`t\r\n\r\nCheck c/rust and ` c/ai `";
    let p3_exp = "Don`t\r\n\r\nCheck [c/rust](tg://community/rust) and ` c/ai `";
    assert_eq!(linkify_community_slugs(p3), p3_exp);
    assert_eq!(linkify_community_slugs(p3_exp), p3_exp);

    // 4. Stray double backticks MUST NOT bleed across blank line into paragraph 2 double-backtick code span
    let p4 = "Weird `` typo\n\nSee c/rust and `` c/python ``";
    let p4_exp = "Weird `` typo\n\nSee [c/rust](tg://community/rust) and `` c/python ``";
    assert_eq!(linkify_community_slugs(p4), p4_exp);

    // 5. Unclosed Markdown link across CRLF blank line MUST have exact parity with LF blank line
    let p5_lf = "[unclosed\n\nSee c/rust](https://example.com)";
    let p5_crlf = "[unclosed\r\n\r\nSee c/rust](https://example.com)";
    assert_eq!(
        linkify_community_slugs(p5_lf),
        "[unclosed\n\nSee [c/rust](tg://community/rust)](https://example.com)"
    );
    assert_eq!(
        linkify_community_slugs(p5_crlf),
        "[unclosed\r\n\r\nSee [c/rust](tg://community/rust)](https://example.com)"
    );

    // 6. Extra edge cases: whitespace-only blank line + tilde fence opener after stray backtick
    let p6 = "Don`t\n   \t \nSee c/rust and ` c/python `";
    assert_eq!(
        linkify_community_slugs(p6),
        "Don`t\n   \t \nSee [c/rust](tg://community/rust) and ` c/python `"
    );
    let p7 = "It`s\n~~~\n` c/rust `\n~~~";
    assert_eq!(linkify_community_slugs(p7), p7);
}

#[test]
fn test_community_state_six_caches_vote_machine_compact_veil_and_algo_sanitize() {
    // C2-D4: sanitize_unit_f64 & sanitize_algo_prefs replace NaN/Inf and clamp bounds
    assert!((sanitize_unit_f64(f64::NAN, 0.35) - 0.35).abs() < 1e-9);
    assert!((sanitize_unit_f64(f64::INFINITY, 0.25) - 0.25).abs() < 1e-9);
    assert!((sanitize_unit_f64(f64::NEG_INFINITY, 0.45) - 0.45).abs() < 1e-9);
    assert_eq!(sanitize_unit_f64(-5.0, 0.5), 0.0);
    assert_eq!(sanitize_unit_f64(99.0, 0.5), 1.0);
    let dirty = AlgoPreferencesDto {
        preset: AlgoPreset::Balanced,
        recency_weight: f64::NAN,
        affinity_weight: f64::INFINITY,
        quality_weight: f64::NEG_INFINITY,
        discovery_ratio: -3.0,
        bot_content_ratio: 42.0,
        show_explanations: true,
        allow_nsfw: false,
    };
    let clean = sanitize_algo_prefs(&dirty);
    let defs = AlgoPreferencesDto::default();
    assert_eq!(clean.recency_weight, defs.recency_weight);
    assert_eq!(clean.affinity_weight, defs.affinity_weight);
    assert_eq!(clean.quality_weight, defs.quality_weight);
    assert_eq!(clean.discovery_ratio, 0.0);
    assert_eq!(clean.bot_content_ratio, 1.0);

    let make_post = |post_id: &str, body: &str| -> CommunityPostDto {
        serde_json::from_value(serde_json::json!({
            "post_id": post_id,
            "author_actor_id": "u:1",
            "author_handle": "tester",
            "author_display_name": "Tester",
            "body": body,
            "created_at_ms": 1_700_000_000_000i64
        }))
        .expect("deserialize test CommunityPostDto")
    };
    let make_actor = || -> CommunityActorDto {
        serde_json::from_value(serde_json::json!({
            "actor_id": "u:1",
            "handle": "tester",
            "display_name": "Tester",
            "created_at_ms": 1_700_000_000_000i64
        }))
        .expect("deserialize test CommunityActorDto")
    };

    // R2-BLOCKER-4 / C2-D6: Compact preview text masks NSFW/Spoiler body when veil_locked
    let mut nsfw_post = make_post("p_nsfw", "TOP_SECRET_NSFW_RAW_BODY_12345");
    nsfw_post.is_nsfw = true;
    let locked_en = compact_post_preview_text(&nsfw_post, true, "en");
    assert!(!locked_en.contains("TOP_SECRET_NSFW_RAW_BODY_12345"));
    assert!(locked_en.contains("NSFW"));
    let unlocked_en = compact_post_preview_text(&nsfw_post, false, "en");
    assert!(unlocked_en.contains("TOP_SECRET_NSFW_RAW_BODY_12345"));

    let mut spoiler_post = make_post("p_spoiler", "DARTH_VADER_SPOILER_SECRET");
    spoiler_post.is_spoiler = true;
    let locked_sp = compact_post_preview_text(&spoiler_post, true, "en");
    assert!(!locked_sp.contains("DARTH_VADER_SPOILER_SECRET"));
    assert!(locked_sp.contains("SPOILER"));

    // R2-BLOCKER-3 / C2-D2: find_post searches actor_profile.recent_posts & search_result.posts
    let mut state = CommunityWorkspaceState::default();
    let mut prof_post = make_post("p_only_prof", "Profile post");
    prof_post.upvotes = 10;
    prof_post.downvotes = 2;
    prof_post.score = 8;
    state.actor_profile = Some(ActorProfileResponse {
        actor: make_actor(),
        recent_posts: vec![prof_post],
        recent_comments: Vec::new(),
        moderated_communities: Vec::new(),
    });
    let mut search_post = make_post("p_only_search", "Search post");
    search_post.upvotes = 5;
    search_post.downvotes = 1;
    search_post.score = 4;
    state.search_result = Some(CommunitySearchResultDto {
        query: "rust".to_string(),
        posts: vec![search_post],
        ..Default::default()
    });

    assert!(state.find_post("p_only_prof").is_some());
    assert!(state.find_post("p_only_search").is_some());

    // Vote flip (+1 -> -1 delta -2), toggle-off (-1 -> 0 exact score), and error rollback
    let (d1, snap1) = state.apply_optimistic_vote("p_only_prof", 1);
    assert_eq!(d1, 1);
    assert!(snap1.is_some());
    assert_eq!(state.find_post("p_only_prof").unwrap().score, 9);
    let (d2, snap2) = state.apply_optimistic_vote("p_only_prof", -1);
    assert_eq!(d2, -1);
    assert!(snap2.is_some());
    assert_eq!(state.find_post("p_only_prof").unwrap().score, 7);
    let (d3, _snap3) = state.apply_optimistic_vote("p_only_prof", -1);
    assert_eq!(d3, 0);
    assert_eq!(state.find_post("p_only_prof").unwrap().score, 8);
    // Rollback on search-only post
    let (_, snap_s) = state.apply_optimistic_vote("p_only_search", 1);
    assert_eq!(state.find_post("p_only_search").unwrap().score, 5);
    state.rollback_vote(
        "p_only_search",
        snap_s.expect("search post rollback snapshot"),
    );
    assert_eq!(state.find_post("p_only_search").unwrap().score, 4);
    let like_snap = state
        .apply_optimistic_like("p_only_search")
        .expect("search like snap");
    assert!(state.find_post("p_only_search").unwrap().viewer_liked);
    state.rollback_like("p_only_search", like_snap);
    assert!(!state.find_post("p_only_search").unwrap().viewer_liked);
}
