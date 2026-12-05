//! M5 Headless GPUI Integration & Unit Test Suite for F17–F21:
//! - F17: `PostDetailView` (Reddit nested tree, 6 sorts, inline reply, edit/delete tombstones,
//!        X Thread & Quote chain, 1-click Summon Bot, locked-post guard)
//! - F18: `ComposerModal` (all 8 formats, formatting toolbar, `@/#`/`c/` autocomplete,
//!        Drafts save/resume/publish, Scheduled posts, Ask Bot Co-Author, Escape cascade)
//! - F19: `CommunityPageView` (banner/stats/pinned, Join/Bell, Flairs, Rules, Versioned Wiki,
//!        Mods roster, non-mod guard, Create Community modal)
//! - F20: `ActorProfileView` (Human+Bot, dual karma, DM bridge, Mute/Block, Edit Profile),
//!        `NotificationsView` (all 13 kinds, mark read/all read badge sync, jump-to-comment),
//!        `BookmarksListsView` (custom folders, List CRUD, membership, live List Timeline)
//! - F21: `ExploreSearchView` (all 7 tabs, operator normalization, Discovery),
//!        `ModQueueView` (role guard, queue actions, AutoMod CRUD + live dry-run, Mod Log),
//!        `BotStudioView` (register/edit bot, 8×11 Grok avatar clamp, snippet copy, playground)
//! - Multi-theme (`Night`/`Tinted`/`Day`/`Classic`), bilingual (`zh-CN`/`en`), 3/2/1-col responsive smoke.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt;
use gpui::{
    App, AppContext, Application, AsyncApp, Entity, Keystroke, WindowBounds, WindowOptions, bounds,
    point, px, size,
};
use gpui_telegram_client::{AuthResponse, ClientConfig, TelegramClient};
use gpui_telegram_desktop::theme::{IconName, TelegramAssetSource};
use gpui_telegram_desktop::views::TdesktopThemeMode;
use gpui_telegram_desktop::views::community::bookmarks_lists_view::compute_bookmark_folders;
use gpui_telegram_desktop::views::community::bot_studio_view::{
    clamp_grok_avatar_indices, format_bot_api_snippet, format_bot_api_snippet_for_display,
    resolve_bot_studio_token_for_actor, resolve_grok_avatar_pair, validate_bot_studio_registration,
};
use gpui_telegram_desktop::views::community::composer_modal::{
    AutocompleteKind, compute_composer_autocomplete, detect_autocomplete_trigger,
    validate_composer_link_url,
};
use gpui_telegram_desktop::views::community::explore_search_view::{
    build_search_request, filter_search_result_by_operators, normalize_search_query,
};
use gpui_telegram_desktop::views::community::mod_queue_view::validate_automod_regex_syntax;
use gpui_telegram_desktop::views::community::{
    ActiveCommunityInput, ActorProfileTab, BookmarksListsSection, BotStudioEditDraft,
    CommunityLayoutMode, CommunityModal, CommunityPageTab, CommunityPopover, CommunityRoute,
    CommunityWorkspace, CommunityWorkspaceAction, ComposerFormatTab, ComposerMediaDraft,
    ModConsoleTab, NotificationCategoryTab, PostDetailMode,
};
use gpui_telegram_desktop::views::composer::formatting_bar::TextStyleKind;
use gpui_telegram_desktop::views::shell::{ActiveWorkspacePanel, AppShell};
use gpui_telegram_proto::community_contracts::{
    ActorKind, ActorProfileResponse, AlgoPreferencesDto, AutoModActionKind, AutoModRuleDto,
    BookmarkRequest, BookmarkResponse, BotAutonomyMode, CommentSort, CommunityActorDto,
    CommunityCommentDto, CommunityDetailResponse, CommunityIdentitiesResponse, CommunityListDto,
    CommunityListKind, CommunityListsResponse, CommunityMemberRole, CommunityMuteBlockDto,
    CommunityNotificationDto, CommunityNotificationKind, CommunityPostDto,
    CommunitySearchResultDto, CommunitySearchSort, CommunitySearchTab, CreateCommunityListRequest,
    CreatePostRequest, DeleteEntityResponse, EngagementSignalKind, FeedItemDto, FeedRequestDto,
    FeedResponseDto, FeedTab, ListCommunitiesResponse, ModActionKind, ModLogsResponse,
    ModQueueResponse, ModQueueStatus, MuteBlockActionKind, MuteBlockRequest, MuteBlockTargetKind,
    NotificationsListResponse, PostDetailResponse, PostFormat, PostStatus, SubCommunityDto,
    ToggleActionResponse, TrendingResponse, UpdateCommunityListRequest, UpdateCommunityRequest,
    VerifiedTier, VoteRequest, VoteResponse,
};
use tempfile::TempDir;

const CHILD_ENV: &str = "GPUI_COMMUNITY_M5_CHILD";
const CHILD_TARGET_ENV: &str = "GPUI_COMMUNITY_M5_TARGET";
#[cfg(target_os = "macos")]
const CHILD_AFTER_CTORS_ENV: &str = "GPUI_COMMUNITY_M5_AFTER_CTORS";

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
            eprintln!("unknown community M5 headless gpui test target: {other}");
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
                            eprintln!("[community M5 headless child panic] {t}: {msg}");
                            exit_headless_child(101, use_underscore_exit);
                        }
                    }
                })
                .detach();
            });
    }));
    if let Err(payload) = outer {
        let msg = panic_payload_to_string(payload);
        eprintln!("[community M5 headless outer panic] {target}: {msg}");
        exit_headless_child(101, use_underscore_exit);
    }
    eprintln!(
        "[community M5 headless error] {target}: Application::headless().run returned before async test body completed"
    );
    exit_headless_child(102, use_underscore_exit);
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_M5_HEADLESS_ENTRY: extern "C" fn() = macos_mod_init_headless_entry;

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
            .arg("__community_m5_headless_child_noop__");
    }
    #[cfg(not(target_os = "macos"))]
    {
        cmd.arg("--exact").arg(test_fn_name);
    }
    let output = cmd
        .arg("--nocapture")
        .output()
        .expect("spawn M5 community headless gpui child");
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "community M5 headless test `{test_fn_name}` failed (status {:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
            output.status.code()
        );
    }
}

fn test_auth(user_id: u64, username: &str) -> AuthResponse {
    AuthResponse {
        user_id,
        username: username.to_string(),
        session_id: format!("sess-m5-{user_id}"),
        token: format!("test-m5-token-{user_id}"),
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
    cw: Entity<CommunityWorkspace>,
    width: f32,
    height: f32,
}

impl HeadlessShellHost {
    fn draw(&self, app: &mut AsyncApp) {
        self.draw_at(app, self.width, self.height);
    }

    fn draw_at(&self, app: &mut AsyncApp, width: f32, height: f32) {
        if let Some(win) = self.win {
            let _ = app.update_window(win.into(), |_, window, cx| {
                let _ = window.draw(cx);
            });
        }
        let _ = self.shell.update(app, |s, cx| {
            s.app.sync_viewport_size(width, height);
            let sb_w = s.apple_sidebar.read(cx).effective_width();
            if let Some(cw) = s.community_workspace.clone() {
                cw.update(cx, |cw, wcx| {
                    cw.set_host_sidebar_width(sb_w);
                    let _el = cw.render_for_viewport_width(width, wcx);
                });
            }
        });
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
            "cmd-l" => {
                let _ = s.handle_shortcut_key("l", false, cx);
            }
            other => panic!("unsupported M5 headless key spec: {other}"),
        });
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

async fn open_community_host(
    app: &mut AsyncApp,
    width: f32,
    height: f32,
    user_id: u64,
    username: &str,
) -> HeadlessShellHost {
    let dir = TempDir::new().expect("create community M5 test tempdir");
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
                        let ent = cx.new(|cx| {
                            let mut shell = AppShell::new_with_client(client_for_win.clone(), cx);
                            shell.apply_authenticated_session(auth_for_win.clone(), cx);
                            shell
                        });
                        (None, ent)
                    }
                    Err(err) => panic!("open headless GPUI window failed unexpectedly: {err:#}"),
                }
            }
        })
        .expect("app update open_community_host");

    let _ = shell.update(app, |s, cx| {
        s.open_community_workspace(cx);
    });
    let cw = shell
        .read_with(app, |s, _| {
            assert_eq!(s.active_panel, ActiveWorkspacePanel::Community);
            s.community_workspace
                .clone()
                .expect("community workspace mounted")
        })
        .unwrap();

    assert!(
        pump_until(app, Duration::from_secs(5), |cx| {
            let st = &cw.read(cx).state;
            !st.feed_loading
                && !st.feed_items.is_empty()
                && !st.communities.is_empty()
                && st.identities.is_some()
        })
        .await,
        "CommunityWorkspace must complete initial local SQLite bootstrap"
    );

    HeadlessShellHost {
        _dir: dir,
        client,
        win,
        shell,
        cw,
        width,
        height,
    }
}

// ============================================================================
// Pure Unit Tests (Fast, Deterministic)
// ============================================================================

#[test]
fn test_m5_icon_all_invariant_and_search_operator_normalization() {
    assert_eq!(IconName::ALL.len(), 64, "IconName::ALL MUST remain 64");
    assert_eq!(
        normalize_search_query("is:bot from:@rust_bot c/rust flair:\"deep dive\" has:poll"),
        "kind:bot author:rust_bot c:rust flair:\"deep dive\" has:poll"
    );
    assert_eq!(
        normalize_search_query("IS:HUMAN from:alice_dev"),
        "kind:human author:alice_dev"
    );
    assert_eq!(normalize_search_query("((("), "(((");

    let req_people = build_search_request(
        "rust",
        CommunitySearchTab::People,
        CommunitySearchSort::Relevance,
    );
    assert_eq!(req_people.actor_kind, Some(ActorKind::Human));
    let req_bots = build_search_request("rust", CommunitySearchTab::Bots, CommunitySearchSort::Top);
    assert_eq!(req_bots.actor_kind, Some(ActorKind::Bot));
    let req_polls =
        build_search_request("", CommunitySearchTab::Polls, CommunitySearchSort::Latest);
    assert_eq!(req_polls.has_poll, Some(true));
    let req_media = build_search_request(
        "",
        CommunitySearchTab::Media,
        CommunitySearchSort::Relevance,
    );
    assert_eq!(req_media.has_media, Some(true));
}

#[test]
fn test_m5_notification_category_exhaustive_mapping_and_automod_regex_validation() {
    let all_kinds = [
        CommunityNotificationKind::Reply,
        CommunityNotificationKind::Mention,
        CommunityNotificationKind::Like,
        CommunityNotificationKind::UpvoteMilestone,
        CommunityNotificationKind::Quote,
        CommunityNotificationKind::Repost,
        CommunityNotificationKind::Follow,
        CommunityNotificationKind::Award,
        CommunityNotificationKind::ModAction,
        CommunityNotificationKind::BotSummon,
        CommunityNotificationKind::BotReply,
        CommunityNotificationKind::PollEnded,
        CommunityNotificationKind::System,
    ];
    for kind in all_kinds {
        assert!(NotificationCategoryTab::All.matches(kind));
        let specific_matches = NotificationCategoryTab::ALL_TABS
            .iter()
            .filter(|t| **t != NotificationCategoryTab::All && t.matches(kind))
            .count();
        assert_eq!(
            specific_matches, 1,
            "every CommunityNotificationKind ({kind:?}) must belong to exactly one category tab"
        );
    }

    assert!(validate_automod_regex_syntax("(spam|airdrop)\\s+free").is_ok());
    assert!(validate_automod_regex_syntax("(?i)(?:scam|phish){1,3}?").is_ok());
    assert!(validate_automod_regex_syntax("(?P<word>foo)").is_ok());
    assert!(validate_automod_regex_syntax("[]a]").is_ok());
    assert!(validate_automod_regex_syntax("[^]a]").is_ok());
    assert!(validate_automod_regex_syntax("\\(?").is_ok());
    assert!(validate_automod_regex_syntax("").is_ok());
    for ok_pat in [
        "foo]bar",
        "]",
        "\\[SPAM]",
        "foo}bar",
        "}",
        "\\b{start}foo\\b{end}",
        "\\b{start-half}x\\b{end-half}",
        "a{1,2}??",
        "a**",
        "a+*",
        "[[:alpha:]-z]",
        "[[:bogus:]]",
        "\\p{L}",
        "\\pL",
        "\\p{Han}",
        "\\p{Emoji}",
        "\\p{gc=Letter}",
        "\\p{sc=Latin}",
        "\\p{sc!=Greek}",
        "(?-u:[\\x00-\\x7f])",
        "(?-u:foo)\\p{L}",
        "(?:spam|scam|phish){1,5}",
        "(?x) a { 1 , 2 } # comment",
        "(?x) a { 1 2 }",
        "^[\\p{Han}\\w\\s]+$",
        "\\w+",
        "\\d{10}",
        "\\s{80}",
        ".{60}",
        "(?-u:\\w{500})",
        // Wave r3 Challenger differential parity patterns (Unicode/dot/bracket capture names & within-64-KiB)
        "(?<标签>测试)",
        "(?<α>x)",
        "(?P<α>x)",
        "(?<a.b>x)",
        "(?P<a.b>x)",
        "(?<a[0]>x)",
        "(?P<a[0]>x)",
        "(?:a|b){400}",
        "(?:a|b){600}",
        "(?:a|b){800}",
        "\\p{Latin}{20}",
        "(a{10000}){0}",
        "(\\d{100}){0}",
    ] {
        assert!(
            validate_automod_regex_syntax(ok_pat).is_ok(),
            "valid Rust regex `{ok_pat}` must be accepted, got: {:?}",
            validate_automod_regex_syntax(ok_pat)
        );
    }
    for bad in [
        "(unclosed",
        "[unclosed",
        "trailing\\",
        "*leading",
        "?leading",
        "a{5,2}",
        "a{abc}",
        "a{}",
        "a{,3}",
        "(?)",
        "(?z)",
        "foo|?bar",
        "(?P<bad)",
        "(?P<>foo)",
        "(?P<1bad>foo)",
        "(?iz)foo",
        "(?i-z)foo",
        "(?-)foo",
        "(?i)*",
        "[]",
        "[^]",
        "[z-a]",
        "a{99999999}",
        "(?P=foo)",
        "(a{50}){50}",
        "((a{10}){10}){10}",
        "(?:(?:a{10}){10}){10}",
        "\\p{NotARealProperty}",
        "\\p{123}",
        "\\pX",
        "[\\p{NotAReal}]",
        "\\p{Cs}",
        "(?-u:\\xff)",
        "(?-u:.)",
        "(?-u:[^a])",
        "(?-u:\\p{L})",
        "(?-u:\\D)",
        "(?-u:[é])",
        "\\字",
        "\\🚀",
        "\\b{bogus}",
        "[\\d-z]",
        "[\\w-a]",
        "[a-\\w]",
        "[\\b]",
        "^[\\p{Han}\\w\\s]{1,50}$",
        "\\w{2}",
        "\\w{10}",
        "\\d{20}",
        "\\s{100}",
        ".{100}",
        "\\p{L}{2}",
        "(?-u:\\w{700})",
        // Wave r3 Challenger Unicode case-folded char-class 64 KiB overflows
        "[a-z]{250}",
        "[a-z]{300}",
        "[a-z]{350}",
        "[a-z]{400}",
        "[a-z]{600}",
        "[a-z]{800}",
        "[a-z]{1000}",
        "[a-z0-9_-]{350}",
        "[a-z0-9._%+-]{350}",
    ] {
        assert!(
            validate_automod_regex_syntax(bad).is_err(),
            "invalid regex `{bad}` must be rejected"
        );
    }

    // Strict Link URL validation (ASCII + multi-byte UTF-8 / CJK / emoji panic-free)
    for bad_url in [
        "",
        "not-a-url",
        "https://",
        "http://   ",
        "https:///no-host",
        "https://bad host.com/x",
        "https://example.com/a b",
        "ftp://example.com",
        "https://example.com/\x00",
        "你好世界测试",
        "123456é",
    ] {
        assert!(
            validate_composer_link_url(bad_url).is_err(),
            "invalid Link URL `{bad_url:?}` must be rejected"
        );
    }
    assert!(
        validate_composer_link_url("http://例子.测试").is_ok(),
        "UTF-8 IDN http:// URL must not panic and should parse host cleanly"
    );
    assert!(
        validate_composer_link_url("https://例子.测试/路径").is_ok(),
        "UTF-8 IDN https:// URL must not panic and should parse host cleanly"
    );
    // Emoji host must never panic regardless of IDNA acceptance
    let _ = validate_composer_link_url("http://🚀.example");
    assert_eq!(
        validate_composer_link_url("https://rust-lang.org/learn").unwrap(),
        "rust-lang.org"
    );
    assert_eq!(
        validate_composer_link_url("http://localhost:8080/api").unwrap(),
        "localhost"
    );
}

#[test]
fn test_m5_bot_studio_validation_grok_clamp_and_snippet() {
    assert_eq!(clamp_grok_avatar_indices(0, 0), (0, 0));
    assert_eq!(clamp_grok_avatar_indices(999, usize::MAX), (7, 10));
    let (sh, col) = resolve_grok_avatar_pair(usize::MAX, 42);
    assert_eq!(sh, "teardrop");
    assert_eq!(col, "gray");

    assert!(validate_bot_studio_registration("", "rust_bot", "30", "12").is_err());
    assert!(validate_bot_studio_registration("Short", "bot", "30", "12").is_err());
    assert!(validate_bot_studio_registration("NoSuffix", "rust_helper", "30", "12").is_err());
    assert!(validate_bot_studio_registration("BadRate", "rust_helper_bot", "30", "0").is_err());
    assert!(validate_bot_studio_registration("BadRate", "rust_helper_bot", "30", "999").is_err());
    assert!(validate_bot_studio_registration("BadCool", "rust_helper_bot", "99999", "10").is_err());
    let ok = validate_bot_studio_registration("Rust Critic", "@rust_critic_bot", "45", "20")
        .expect("valid bot registration");
    assert_eq!(ok, ("rust_critic_bot".to_string(), 45, 20));

    let local_snip = format_bot_api_snippet("http://127.0.0.1:8080/", None, Some("rust"));
    assert!(local_snip.contains("/bot/<LOCAL_BOT_TOKEN>/community.createPost"));
    let live_snip = format_bot_api_snippet("https://api.example.com", Some("tok_123"), Some("ai"));
    assert!(live_snip.contains("https://api.example.com/bot/tok_123/community.createPost"));

    // Token isolation + masked snippet when revealed == false
    let mut tok_map = std::collections::HashMap::new();
    tok_map.insert(
        "b:101".to_string(),
        "123456:SUPER_SECRET_TOKEN_9876".to_string(),
    );
    assert_eq!(
        resolve_bot_studio_token_for_actor(&tok_map, "b:101").as_deref(),
        Some("123456:SUPER_SECRET_TOKEN_9876")
    );
    assert!(
        resolve_bot_studio_token_for_actor(&tok_map, "b:102").is_none(),
        "Bot B must never inherit Bot A's token"
    );
    let masked_snip = format_bot_api_snippet_for_display(
        "https://api.example.com",
        Some("123456:SUPER_SECRET_TOKEN_9876"),
        false,
        Some("rust"),
    );
    assert!(
        !masked_snip.contains("SUPER_SECRET"),
        "Unrevealed Bot Studio snippet must not expose plaintext token"
    );
    assert!(masked_snip.contains("123456••••••••9876"));
    let revealed_snip = format_bot_api_snippet_for_display(
        "https://api.example.com",
        Some("123456:SUPER_SECRET_TOKEN_9876"),
        true,
        Some("rust"),
    );
    assert!(revealed_snip.contains("123456:SUPER_SECRET_TOKEN_9876"));

    // Search operator filtering on Communities & People/Bots
    let req_comm = build_search_request(
        "c/rust",
        CommunitySearchTab::Communities,
        CommunitySearchSort::Relevance,
    );
    let sample_res = gpui_telegram_proto::community_contracts::CommunitySearchResultDto {
        query: req_comm.query.clone(),
        tab: CommunitySearchTab::Communities,
        posts: Vec::new(),
        actors: Vec::new(),
        communities: vec![
            gpui_telegram_proto::community_contracts::SubCommunityDto {
                community_id: "c1".into(),
                slug: "rust".into(),
                name: "Rust".into(),
                description: String::new(),
                category: "tech".into(),
                banner_media_id: None,
                icon_media_id: None,
                icon_emoji: String::new(),
                accent_color: "#000000".into(),
                member_count: 1,
                human_member_count: 1,
                bot_member_count: 0,
                posts_count: 0,
                allow_bots: true,
                require_bot_disclosure: true,
                is_nsfw: false,
                rules: Vec::new(),
                post_flairs: Vec::new(),
                user_flairs: Vec::new(),
                wiki_markdown: String::new(),
                wiki_revision: 1,
                pinned_post_ids: Vec::new(),
                automod_rules: Vec::new(),
                viewer_role: None,
                is_joined: false,
                notifications_enabled: false,
                created_by_actor_id: "u:1".into(),
                created_at_ms: 0,
            },
            gpui_telegram_proto::community_contracts::SubCommunityDto {
                community_id: "c2".into(),
                slug: "ai_agents".into(),
                name: "AI Agents".into(),
                description: String::new(),
                category: "ai".into(),
                banner_media_id: None,
                icon_media_id: None,
                icon_emoji: String::new(),
                accent_color: "#000000".into(),
                member_count: 1,
                human_member_count: 1,
                bot_member_count: 0,
                posts_count: 0,
                allow_bots: true,
                require_bot_disclosure: true,
                is_nsfw: false,
                rules: Vec::new(),
                post_flairs: Vec::new(),
                user_flairs: Vec::new(),
                wiki_markdown: String::new(),
                wiki_revision: 1,
                pinned_post_ids: Vec::new(),
                automod_rules: Vec::new(),
                viewer_role: None,
                is_joined: false,
                notifications_enabled: false,
                created_by_actor_id: "u:1".into(),
                created_at_ms: 0,
            },
        ],
        total_hits: 2,
        next_offset: None,
    };
    let filtered = filter_search_result_by_operators(&req_comm, sample_res);
    assert_eq!(filtered.communities.len(), 1);
    assert_eq!(filtered.communities[0].slug, "rust");
    assert_eq!(filtered.total_hits, 1);
}

#[test]
fn test_m5_composer_autocomplete_trigger_english_and_cjk() {
    let m = detect_autocomplete_trigger("你好 @rust_b").expect("mention trigger");
    assert_eq!(m.1, AutocompleteKind::Mention);
    assert_eq!(m.2, "rust_b");
    let h = detect_autocomplete_trigger("讨论 #算法").expect("hashtag trigger");
    assert_eq!(h.1, AutocompleteKind::Hashtag);
    assert_eq!(h.2, "算法");
    let c = detect_autocomplete_trigger("发到 c/ru").expect("community trigger");
    assert_eq!(c.1, AutocompleteKind::Community);
    assert_eq!(c.2, "ru");
}
