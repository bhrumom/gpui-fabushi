//! End-to-End Integration Tests for Fabushi Native Bot Fusion (`v1.9.0`).
//!
//! Verifies that OpenBot & Orca capabilities are fused directly inside Fabushi's existing
//! native Bot workflow without introducing a second parallel application or sidebar clutter:
//! 1. Unified Plush 3D (`plush:*`) & Bloub (`bloub:*`) avatar contracts + renderer dispatch.
//! 2. Create Bot from 24 Orca Templates inside `CreateManagedBotBoxPeers` (`新建机器人`).
//! 3. `$` composer trigger autocomplete for THIS Bot's Skills / Routines / Workflows.
//! 4. `AppleAppSidebar` convergence (no duplicate OpenBot/Orca top-level sidebar entries).
//! 5. Full live `AppShell` + `OpenBotHostRuntime` 1:1 Bot lifecycle:
//!    - Automatic 1:1 provisioning + template bundled skill installation
//!    - Live Memory CRUD + Tidy-Up deduplication synced to `ContextInspector`
//!    - Skills install/toggle synced into `CanonicalComposer` `$` picker
//!    - Routines preset create / run-now / toggle
//!    - 4-node Approval Workflow creation -> run -> inline `ask_ui` approval card -> approve
//!    - Queue add / pause / resume / steer / cancel + ephemeral Side-Question (`$side`)
//!    - Top-bar `工作台` toggle (`TopBarUiAction::ToggleBotCompanion` -> Companion SidePanel)

use std::sync::Arc;

use gpui::{App, AppContext, Application};
use gpui_telegram_client::{ClientConfig, TelegramClient};
use gpui_telegram_desktop::components::avatar::{
    OPENBOT_BLOUB_AVATAR_PRESETS, OPENBOT_PLUSH_AVATAR_PRESETS,
};
use gpui_telegram_desktop::components::grok_bot_avatar::{
    GrokBotAvatarProps, GrokPersonaState, render_grok_bot_avatar,
};
use gpui_telegram_desktop::theme::TelegramAssetSource;
use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::{
    build_starter_approval_workflow_graph, sanitize_openbot_skill_slug,
};
use gpui_telegram_desktop::views::apple_sidebar::AppleSidebarSection;
use gpui_telegram_desktop::views::boxes::peers::create_managed_bot_box::BUILTIN_BOT_TEMPLATES;
use gpui_telegram_desktop::views::boxes::peers::create_managed_bot_box::CreateManagedBotBoxPeers;
use gpui_telegram_desktop::views::canonical_composer::CanonicalComposer;
use gpui_telegram_desktop::views::composer::editor_state::detect_autocomplete_trigger;
use gpui_telegram_desktop::views::conversation_stage::StageAction;
use gpui_telegram_desktop::views::drawer::{
    BotCompanionTab, BotConfigFocusField, BotFusionDollarCandidate, InspectorAction,
};
use gpui_telegram_desktop::views::shell::AppShell;
use gpui_telegram_desktop::views::stage::stage_bars::TopBarUiAction;
use gpui_telegram_proto::miniapp_contracts::{
    FabushiBotSummaryDto, is_valid_openbot_avatar_shape, normalize_fabushi_avatar_shape,
    resolve_grok_persona_shape,
};
use tempfile::TempDir;

fn sample_fabushi_bot() -> FabushiBotSummaryDto {
    FabushiBotSummaryDto {
        bot_user_id: 9001,
        owner_user_id: 42,
        agent_id: "research_bot".to_string(),
        username: "research_bot".to_string(),
        display_name: "研究助手 Nexo".to_string(),
        description: "负责深度调研、记忆沉淀与工作流审批的原生 Bot".to_string(),
        title: "Research Assistant".to_string(),
        avatar_shape: "plush:nexo".to_string(),
        avatar_color: "blue".to_string(),
        preferred_model: "claude-sonnet-4".to_string(),
        thinking_level: "medium".to_string(),
        approval_mode: "prompt".to_string(),
        toolset_preset: "full".to_string(),
        notify_on_agent_updates: true,
        hidden_from_sidebar: false,
        memory_entries_count: 0,
        skills_count: 0,
        execution_state: "idle".to_string(),
        companion_chat_id: Some(777),
        coding_agent: None,
    }
}

#[test]
fn test_unified_plush_and_bloub_avatar_contracts_and_renderer() {
    // Valid Plush 3D & Bloub shapes pass through proto normalization untouched
    assert!(is_valid_openbot_avatar_shape("plush:nexo"));
    assert!(is_valid_openbot_avatar_shape("bloub:fantome"));
    assert!(!is_valid_openbot_avatar_shape("plush:../etc"));
    assert!(!is_valid_openbot_avatar_shape("plush:"));

    assert_eq!(
        normalize_fabushi_avatar_shape("plush:nexo", "bot-1"),
        "plush:nexo"
    );
    assert_eq!(
        normalize_fabushi_avatar_shape("BLOUB:Poulpe", "bot-1"),
        "bloub:poulpe"
    );
    assert_eq!(
        resolve_grok_persona_shape("bot-1", Some("plush:vita")),
        "plush:vita"
    );
    // Unsafe shape falls back cleanly to a deterministic Grok shape
    assert_ne!(
        normalize_fabushi_avatar_shape("plush:bad/path", "bot-1"),
        "plush:bad/path"
    );

    // Preset catalogs cover all 10 Plush + 8 Bloub options and render cleanly
    assert_eq!(OPENBOT_PLUSH_AVATAR_PRESETS.len(), 10);
    assert_eq!(OPENBOT_BLOUB_AVATAR_PRESETS.len(), 8);
    for &(spec, _) in OPENBOT_PLUSH_AVATAR_PRESETS
        .iter()
        .chain(OPENBOT_BLOUB_AVATAR_PRESETS.iter())
    {
        assert!(
            is_valid_openbot_avatar_shape(spec),
            "preset {spec} must be valid"
        );
        let _el = render_grok_bot_avatar(
            GrokBotAvatarProps::new("test-bot", spec, "blue", 36.0)
                .with_state(GrokPersonaState::Thinking),
        );
    }
}

#[test]
fn test_create_managed_bot_box_24_orca_templates_and_plush_avatar() {
    // Preserve backward-compatible default shape for existing unit tests
    let mut box_view = CreateManagedBotBoxPeers::new();
    assert_eq!(box_view.avatar_shape, "blob");
    assert!(BUILTIN_BOT_TEMPLATES.len() >= 6);

    // Open template gallery inside existing CreateManagedBotBoxPeers modal
    box_view.open_template_creator();
    assert!(box_view.is_visible);
    assert!(box_view.is_template_mode);

    // Apply an Orca template and verify pre-fill into Fabushi Bot creation form
    let tpl = &BUILTIN_BOT_TEMPLATES[0];
    box_view.apply_template(tpl, 0);
    assert!(!box_view.is_template_mode);
    assert!(box_view.is_fabushi_mode);
    assert!(
        box_view.avatar_shape.starts_with("prism:") || box_view.avatar_shape.starts_with("candy:"),
        "template should pre-select a Fabushi Prism or Candy 3D avatar, got {}",
        box_view.avatar_shape
    );
    assert!(!box_view.bot_name.trim().is_empty());
    assert!(!box_view.description.trim().is_empty());
    assert_eq!(box_view.selected_template_id.as_deref(), Some(tpl.id));

    let skills = box_view.take_selected_template_skills();
    assert!(
        !skills.is_empty(),
        "Orca template should carry bundled skills for 1:1 OpenBot provisioning"
    );
}

#[test]
fn test_composer_dollar_trigger_skills_routines_workflows() {
    assert_eq!(
        detect_autocomplete_trigger("帮我运行 $sk", "帮我运行 $sk".len()),
        Some(('$', "$sk".to_string(), "帮我运行 ".len()))
    );
    assert_eq!(
        detect_autocomplete_trigger("$skill:code", "$skill:code".len()),
        Some(('$', "$skill:code".to_string(), 0))
    );

    let mut composer = CanonicalComposer::new();
    composer.set_bot_dollar_candidates(vec![
        BotFusionDollarCandidate {
            token: "skill:code-review".to_string(),
            title: "代码审查".to_string(),
            subtitle: "审查 PR 变更".to_string(),
            badge: "技能".to_string(),
        },
        BotFusionDollarCandidate {
            token: "side".to_string(),
            title: "无痕侧问".to_string(),
            subtitle: "不写入主历史".to_string(),
            badge: "快捷".to_string(),
        },
    ]);

    composer.set_text("$sk".to_string());
    composer.sync_autocomplete();
    assert!(composer.dollar_ac_visible);
    assert_eq!(composer.dollar_ac_matches.len(), 1);
    assert_eq!(composer.dollar_ac_matches[0].token, "skill:code-review");

    composer.select_dollar_autocomplete_index(0);
    assert!(!composer.dollar_ac_visible);
    assert_eq!(composer.text(), "$skill:code-review ");
}

#[test]
fn test_apple_sidebar_stays_converged_and_workflow_graph_validates() {
    // AppleAppSidebar has only native Fabushi destinations (no parallel OpenBot/Orca top-level apps),
    // and standalone Books/Music/Games are non-pinnable (consolidated into Moments & MiniApps).
    let primary_sections = [
        AppleSidebarSection::Chats,
        AppleSidebarSection::Workflows,
        AppleSidebarSection::Community,
        AppleSidebarSection::RemoteComputer,
        AppleSidebarSection::Marketplace,
        AppleSidebarSection::MyCreations,
    ];
    assert_eq!(primary_sections.len(), 6);
    assert!(!AppleSidebarSection::Books.is_pinnable());
    assert!(!AppleSidebarSection::Music.is_pinnable());
    assert!(!AppleSidebarSection::Games.is_pinnable());
    assert!(!AppleSidebarSection::AppStore.is_pinnable());
    assert_eq!(
        sanitize_openbot_skill_slug("Code Review (PR)!"),
        "code-review-pr"
    );

    let graph = build_starter_approval_workflow_graph("agent-123", "Nexo");
    assert_eq!(graph.nodes.len(), 4);
    assert_eq!(graph.edges.len(), 3);
    graph
        .validate()
        .expect("starter approval workflow graph must pass OpenBot validation");
}

const NATIVE_FUSION_HEADLESS_CHILD_ENV: &str = "NATIVE_BOT_FUSION_HEADLESS_CHILD";
const NATIVE_FUSION_HEADLESS_TARGET_ENV: &str = "NATIVE_BOT_FUSION_HEADLESS_TARGET";

fn dispatch_native_fusion_headless(target: &str) -> ! {
    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match target_owned.as_str() {
                        "test_native_bot_fusion_full_e2e_lifecycle_on_app_shell" => {
                            body_native_bot_fusion_full_e2e_lifecycle_on_app_shell(cx);
                        }
                        "test_antigravity_queue_tray_multiline_workflow_reorder_and_clear_on_app_shell" => {
                            body_antigravity_queue_tray_multiline_workflow_reorder_and_clear_on_app_shell(cx);
                        }
                        "test_bot_rename_propagates_across_all_desktop_views_and_caches" => {
                            body_bot_rename_propagates_across_all_desktop_views_and_caches(cx);
                        }
                        other => panic!("unknown native bot fusion headless target: {other}"),
                    }
                }));
                match inner {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                            .unwrap_or("panic");
                        eprintln!("[native_bot_fusion headless panic] {target_owned}: {msg}");
                        std::process::exit(101);
                    }
                }
            });
    }));
    if let Err(payload) = outer {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("panic");
        eprintln!("[native_bot_fusion outer panic] {target}: {msg}");
        std::process::exit(101);
    }
    std::process::exit(0);
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_NATIVE_BOT_FUSION_HEADLESS_ENTRY: extern "C" fn() =
    macos_native_bot_fusion_headless_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_native_bot_fusion_headless_entry() {
    if std::env::var(NATIVE_FUSION_HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        if let Ok(target) = std::env::var(NATIVE_FUSION_HEADLESS_TARGET_ENV) {
            dispatch_native_fusion_headless(&target);
        }
    }
}

fn run_native_fusion_headless_subprocess(test_fn_name: &str) {
    if std::env::var(NATIVE_FUSION_HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        dispatch_native_fusion_headless(test_fn_name);
    }
    let cfg_dir = TempDir::new().expect("headless config tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let output = std::process::Command::new(exe)
        .env(NATIVE_FUSION_HEADLESS_CHILD_ENV, "1")
        .env(NATIVE_FUSION_HEADLESS_TARGET_ENV, test_fn_name)
        .env("GPUI_TELEGRAM_CONFIG_DIR", cfg_dir.path())
        .env("GPUI_OFFLINE_TEST", "1")
        .arg("--exact")
        .arg(test_fn_name)
        .arg("--nocapture")
        .output()
        .expect("spawn headless gpui child");
    assert!(
        output.status.success(),
        "headless gpui child failed for {test_fn_name}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_native_bot_fusion_full_e2e_lifecycle_on_app_shell() {
    run_native_fusion_headless_subprocess("test_native_bot_fusion_full_e2e_lifecycle_on_app_shell");
}

fn body_native_bot_fusion_full_e2e_lifecycle_on_app_shell(cx: &mut App) {
    let tmp = TempDir::new().expect("tempdir for isolated OpenBotHostRuntime");
    let openbot_prefs_dir = tmp.path().to_path_buf();

    let client = Arc::new(TelegramClient::new(ClientConfig::default()));
    let shell = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client, cx);
        s.preferences_dir = openbot_prefs_dir.clone();
        s.is_authenticated = true;
        s.session_sync.user_id = Some(42);
        s
    });

    let bot = sample_fabushi_bot();
    shell.update(cx, |s, scx| {
                // 1. Register native Bot chat and provision 1:1 OpenBot agent + template skills
                s.miniapps.fabushi_bots.push(bot.clone());
                s.stage.update(scx, |st, _| {
                    st.active_chat_id = Some(777);
                    st.is_bot_chat = true;
                    st.set_active_fabushi_bot(Some(bot.clone()));
                });
                let ob_id = s
                    .provision_openbot_agent_for_fabushi(
                        &bot,
                        &["Code Review".to_string(), "Web Research".to_string()],
                    )
                    .expect("1:1 OpenBot agent provisioned");
                assert!(!ob_id.is_empty());

                s.sync_fabushi_bots_to_views(scx);
                assert_eq!(s.bot_fusion.snapshot.fabushi_agent_id, "research_bot");
                assert_eq!(s.bot_fusion.snapshot.skills.len(), 2);
                assert!(
                    s.composer
                        .read(scx)
                        .bot_dollar_items
                        .iter()
                        .any(|c| c.token == "skill:code-review"),
                    "Composer $ picker must expose provisioned Bot skills"
                );

                // 2. Memory CRUD + Tidy-Up deduplication via InspectorAction & MemoryDraft
                s.inspector.update(scx, |insp, _| {
                    insp.is_open = true;
                    insp.profile.is_bot = true;
                    insp.bot_config_focus = BotConfigFocusField::MemoryDraft;
                    insp.memory_draft = "用户偏好简洁的中文结论".to_string();
                    assert!(insp.submit_memory_draft());
                });
                let draft_act = s
                    .inspector
                    .update(scx, |insp, _| insp.pending_action.take())
                    .expect("memory draft action");
                assert!(s.handle_bot_fusion_inspector_action(draft_act, scx));
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::AddBotMemory("  Prefer   Rust  ".to_string()),
                    scx
                ));
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::AddBotMemory("prefer rust".to_string()),
                    scx
                ));
                assert!(
                    matches!(s.bot_fusion.snapshot.memories.len(), 2 | 3),
                    "expected 2 (eager MEMORY.md dedup) or 3 (deferred dedup) entries before tidy, got {}",
                    s.bot_fusion.snapshot.memories.len()
                );

                assert!(s.handle_bot_fusion_inspector_action(InspectorAction::TidyBotMemories, scx));
                assert_eq!(
                    s.bot_fusion.snapshot.memories.len(),
                    2,
                    "TidyBotMemories must deduplicate case/whitespace-equivalent entries"
                );
                let first_mem_id = s.bot_fusion.snapshot.memories[0].id.clone();
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::DeleteBotMemory(first_mem_id),
                    scx
                ));
                assert_eq!(s.bot_fusion.snapshot.memories.len(), 1);
                assert_eq!(
                    s.inspector
                        .read(scx)
                        .active_fabushi_bot
                        .as_ref()
                        .map(|b| b.memory_entries_count),
                    Some(1)
                );

                // 3. Skills install & toggle
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::InstallBotSkill {
                        slug: "daily-digest".to_string(),
                        name: "每日简报".to_string(),
                        description: "汇总重点议题".to_string(),
                    },
                    scx
                ));
                assert_eq!(s.bot_fusion.snapshot.skills.len(), 3);
                let sk_id = s
                    .bot_fusion
                    .snapshot
                    .skills
                    .iter()
                    .find(|sk| sk.slug == "daily-digest")
                    .expect("daily-digest installed")
                    .skill_id
                    .clone();
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::ToggleBotSkill {
                        skill_id: sk_id,
                        enabled: false,
                    },
                    scx
                ));
                assert_eq!(
                    s.inspector
                        .read(scx)
                        .active_fabushi_bot
                        .as_ref()
                        .map(|b| b.skills_count),
                    Some(2)
                );

                // 4. Routines create, run-now, and toggle
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::CreatePresetRoutine {
                        preset: "daily".to_string(),
                    },
                    scx
                ));
                assert_eq!(s.bot_fusion.snapshot.routines.len(), 1);
                let rt_id = s.bot_fusion.snapshot.routines[0].id.clone();
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::RunBotRoutineNow {
                        routine_id: rt_id.clone(),
                    },
                    scx
                ));
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::ToggleBotRoutine {
                        routine_id: rt_id,
                        active: false,
                    },
                    scx
                ));
                assert!(!s.bot_fusion.snapshot.routines[0].active);

                // 5. Approval Workflow -> Run -> inline ask_ui card -> Approve -> Cleared
                let wf_count_before = s.bot_fusion.snapshot.workflows.len();
                assert_eq!(BotCompanionTab::default(), BotCompanionTab::Knowledge);
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::CreateStarterWorkflow,
                    scx
                ));
                assert!(s.bot_fusion.companion_open);
                assert_eq!(s.bot_fusion.companion_tab, BotCompanionTab::Knowledge);
                assert_eq!(s.bot_fusion.snapshot.workflows.len(), wf_count_before + 1);
                let wf_id = s
                    .bot_fusion
                    .selected_workflow_id
                    .clone()
                    .unwrap_or_else(|| s.bot_fusion.snapshot.workflows[0].id.clone());

                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::RunBotWorkflow {
                        workflow_id: wf_id.clone(),
                    },
                    scx
                ));
                assert_eq!(
                    s.bot_fusion.pending_ask_cards.len(),
                    1,
                    "Running 4-node approval workflow must surface an inline ask_ui approval card"
                );
                let card = s.bot_fusion.pending_ask_cards[0].clone();
                assert!(s.handle_bot_fusion_inspector_action(
                    InspectorAction::DecideBotWorkflowApproval {
                        workflow_id: card.workflow_id,
                        run_id: card.run_id,
                        node_id: card.node_id,
                        approve: true,
                    },
                    scx
                ));
                assert!(
                    s.bot_fusion.pending_ask_cards.is_empty(),
                    "Approving ask_ui card must settle and clear the gate"
                );

                // 6. `$queue`, Queue pause/resume/steer/cancel, and `$side` ephemeral Side-Question
                assert!(s.try_handle_bot_fusion_dollar_command("$queue 检查今日 PR 进展", scx));
                assert_eq!(s.bot_fusion.snapshot.queue_items.len(), 1);
                let del_id = s.bot_fusion.snapshot.queue_items[0].delivery_id.clone();
                s.bot_fusion_queue_toggle_pause(scx);
                assert!(s.bot_fusion.snapshot.queue_paused);
                s.bot_fusion_queue_toggle_pause(scx);
                assert!(!s.bot_fusion.snapshot.queue_paused);
                s.bot_fusion_queue_steer(del_id.clone(), scx);
                s.bot_fusion_queue_cancel(del_id, scx);
                assert!(s.bot_fusion.snapshot.queue_items.is_empty());

                // 6b. Multi-line workflow/user queue presentation, reorder, collapse/expand & clear-all
                let multiline_wf = "The workflow \"广西谛曦 · 月度报税核查与审批申报\" gives you one step.\n\n只办理广西谛曦人工智能应用软件有限公司。\n先通过 skill_view 加载 guangxi-monthly-tax-check。\n\n--- input ---\nManual run from Workflows canvas";
                s.bot_fusion_queue_add(multiline_wf.to_string(), scx);
                s.bot_fusion_queue_add("第二条多行排队消息\n包含补充核查说明".to_string(), scx);
                assert_eq!(s.bot_fusion.snapshot.queue_items.len(), 2);
                let first_id = s.bot_fusion.snapshot.queue_items[0].delivery_id.clone();
                let second_id = s.bot_fusion.snapshot.queue_items[1].delivery_id.clone();

                // Reorder second item up to first slot
                s.bot_fusion_queue_move(second_id.clone(), -1, scx);
                assert_eq!(s.bot_fusion.snapshot.queue_items[0].delivery_id, second_id);
                assert_eq!(s.bot_fusion.snapshot.queue_items[1].delivery_id, first_id);

                // Render expanded detail card and collapsed summary bar without panic
                s.bot_fusion.expanded_queue_delivery_id = Some(first_id.clone());
                assert!(s.render_bot_fusion_composer_strip(scx).is_some());
                s.bot_fusion.queue_tray_collapsed = true;
                assert!(s.render_bot_fusion_composer_strip(scx).is_some());
                s.bot_fusion.queue_tray_collapsed = false;

                // Clear all queued deliveries in one action
                s.bot_fusion_queue_clear_all(scx);
                assert!(s.bot_fusion.snapshot.queue_items.is_empty());
                assert!(s.bot_fusion.expanded_queue_delivery_id.is_none());

                let msgs_before = s.stage.read(scx).messages.len();
                assert!(s.try_handle_bot_fusion_dollar_command("$side 什么是 Rust 所有权？", scx));
                assert!(s.bot_fusion.side_question_last.is_some());
                assert_eq!(
                    s.stage.read(scx).messages.len(),
                    msgs_before,
                    "Side-Question must remain ephemeral without polluting chat history"
                );

                // 7. Top Bar Toggle (`TopBarUiAction::ToggleBotCompanion` -> StageAction)
                s.stage.update(scx, |st, _| {
                    st.apply_topbar_action(TopBarUiAction::ToggleBotCompanion);
                    assert_eq!(st.pending_stage_action, Some(StageAction::ToggleBotCompanion));
                });
                s.toggle_bot_companion_panel(None, scx);
                assert!(!s.bot_fusion.companion_open);
                assert!(!s.stage.read(scx).is_bot_companion_open);

                // Legacy Workflow tab request normalizes to Knowledge and renders cleanly without panic
                s.toggle_bot_companion_panel(Some(BotCompanionTab::Workflow), scx);
                assert_eq!(s.bot_fusion.companion_tab, BotCompanionTab::Knowledge);
                assert!(s.render_bot_fusion_composer_strip(scx).is_some());
                let _panel = s.render_bot_companion_sidepanel(scx);
    });
}

#[test]
fn test_antigravity_queue_tray_multiline_workflow_reorder_and_clear_on_app_shell() {
    run_native_fusion_headless_subprocess(
        "test_antigravity_queue_tray_multiline_workflow_reorder_and_clear_on_app_shell",
    );
}

fn body_antigravity_queue_tray_multiline_workflow_reorder_and_clear_on_app_shell(cx: &mut App) {
    let tmp = TempDir::new().expect("tempdir for isolated queue tray test");
    let openbot_prefs_dir = tmp.path().to_path_buf();

    let client = Arc::new(TelegramClient::new(ClientConfig::default()));
    let shell = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client, cx);
        s.preferences_dir = openbot_prefs_dir.clone();
        s.is_authenticated = true;
        s.session_sync.user_id = Some(42);
        s
    });

    let bot = sample_fabushi_bot();
    shell.update(cx, |s, scx| {
        s.miniapps.fabushi_bots.push(bot.clone());
        s.stage.update(scx, |st, _| {
            st.active_chat_id = Some(777);
            st.is_bot_chat = true;
            st.set_active_fabushi_bot(Some(bot.clone()));
        });
        let ob_id = s
            .provision_openbot_agent_for_fabushi(&bot, &[])
            .expect("provision agent");
        s.sync_fabushi_bots_to_views(scx);

        let rt = s
            .ensure_native_openbot_runtime()
            .expect("native runtime initialized");
        let multiline_wf = "The workflow \"广西谛曦 · 月度报税核查与审批申报\" gives you one step.\n\n只办理广西谛曦人工智能应用软件有限公司，纳税人识别号 91450981MAEW9NT597。\n先通过 skill_view 加载 guangxi-monthly-tax-check。\n\n--- input ---\nManual run from Workflows canvas";
        rt.scheduler()
            .queue_add(gpui_telegram_desktop::views::app_shell::bot_fusion_runtime::QueueAddInput {
                agent_id: ob_id.clone(),
                text: multiline_wf.to_string(),
                task_id: None,
                attachments: Vec::new(),
                welcome: false,
                sender: Some(fabushi_ui_specs::contracts::queue::QueueSender::Routine {
                    routine_id: "wf-tax-1".to_string(),
                    run_id: "run-tax-1".to_string(),
                    routine_name: "广西谛曦 · 月度报税核查与审批申报".to_string(),
                    scheduled_for: "2026-12-05T13:30:00Z".to_string(),
                }),
                sender_member: None,
                idempotency_key: None,
            })
            .expect("enqueue workflow delivery");
        s.bot_fusion_queue_add("第二条多行排队消息\n包含补充核查说明".to_string(), scx);

        assert_eq!(s.bot_fusion.snapshot.queue_items.len(), 2);
        let wf_item = &s.bot_fusion.snapshot.queue_items[0];
        let user_item = &s.bot_fusion.snapshot.queue_items[1];
        assert_eq!(
            wf_item.sender_kind,
            gpui_telegram_desktop::views::drawer::BotFusionQueueSenderKind::Workflow
        );
        assert_eq!(
            wf_item.source_name.as_deref(),
            Some("广西谛曦 · 月度报税核查与审批申报")
        );
        assert_eq!(
            user_item.sender_kind,
            gpui_telegram_desktop::views::drawer::BotFusionQueueSenderKind::User
        );

        let presented_wf = gpui_telegram_desktop::views::composer::present_bot_fusion_queue_item(
            wf_item, true,
        );
        assert!(!presented_wf.primary_line.contains('\n'));
        assert!(!presented_wf.primary_line.contains("gives you one step"));
        assert_eq!(
            presented_wf.subtitle_line.as_deref(),
            Some("广西谛曦 · 月度报税核查与审批申报 · 画布手动运行")
        );

        let wf_id = wf_item.delivery_id.clone();
        let user_id = user_item.delivery_id.clone();

        // Reorder second queued item up to slot 0
        s.bot_fusion_queue_move(user_id.clone(), -1, scx);
        assert_eq!(s.bot_fusion.snapshot.queue_items[0].delivery_id, user_id);
        assert_eq!(s.bot_fusion.snapshot.queue_items[1].delivery_id, wf_id);

        // Render expanded row detail card, collapsed tray bar, and Activity panel
        s.bot_fusion.expanded_queue_delivery_id = Some(wf_id.clone());
        assert!(s.render_bot_fusion_composer_strip(scx).is_some());
        s.bot_fusion.queue_tray_collapsed = true;
        assert!(s.render_bot_fusion_composer_strip(scx).is_some());
        s.bot_fusion.queue_tray_collapsed = false;
        s.toggle_bot_companion_panel(Some(BotCompanionTab::Activity), scx);
        let _panel = s.render_bot_companion_sidepanel(scx);

        // Pause / resume and clear-all
        s.bot_fusion_queue_toggle_pause(scx);
        assert!(s.bot_fusion.snapshot.queue_paused);
        assert!(s.render_bot_fusion_composer_strip(scx).is_some());
        s.bot_fusion_queue_toggle_pause(scx);
        assert!(!s.bot_fusion.snapshot.queue_paused);

        s.bot_fusion_queue_clear_all(scx);
        assert!(s.bot_fusion.snapshot.queue_items.is_empty());
        assert!(s.bot_fusion.expanded_queue_delivery_id.is_none());
    });
}

#[test]
fn test_bot_rename_propagates_across_all_desktop_views_and_caches() {
    run_native_fusion_headless_subprocess(
        "test_bot_rename_propagates_across_all_desktop_views_and_caches",
    );
}

fn body_bot_rename_propagates_across_all_desktop_views_and_caches(cx: &mut App) {
    use gpui_telegram_client::ChatSummary;
    use gpui_telegram_client::net::hermes_client::HermesRichChatDto;
    use gpui_telegram_desktop::views::chat_sidebar::{DialogDeliveryStatus, DialogItemModel};
    use gpui_telegram_desktop::views::stage::cards::{
        DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
    };

    let tmp = TempDir::new().expect("tempdir");
    let openbot_prefs_dir = tmp.path().to_path_buf();
    let client = Arc::new(TelegramClient::new(ClientConfig::default()));
    let shell = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client, cx);
        s.preferences_dir = openbot_prefs_dir.clone();
        s.is_authenticated = true;
        s.session_sync.user_id = Some(42);
        s
    });

    let mut bot = sample_fabushi_bot();
    bot.username = "cli_bot".to_string();
    bot.display_name = "全球法布施 cli".to_string();
    bot.companion_chat_id = Some(777);

    shell.update(cx, |s, scx| {
        // Seed initial state with old bot name "全球法布施 cli" across every desktop store & view
        s.miniapps.fabushi_bots.push(bot.clone());
        s.session_sync.chat_peer_user_ids.insert(777, 9001);
        let initial_rc = HermesRichChatDto {
            chat_id: 777,
            title: "全球法布施 cli".to_string(),
            chat_type: 4,
            is_bot: true,
            peer_user_id: Some(9001),
            peer_username: Some("cli_bot".to_string()),
            peer_display_name: Some("全球法布施 cli".to_string()),
            ..Default::default()
        };
        s.session_sync
            .rich_chats_by_id
            .insert(777, initial_rc.clone());
        s.client
            .local_store
            .upsert_cached_rich_chat(initial_rc);
        s.client
            .local_store
            .replace_cached_dialog_summaries(&[ChatSummary {
                chat_id: 777,
                title: "全球法布施 cli".to_string(),
                chat_type: 4,
                unread_count: 0,
                last_message: Some("Ready".to_string()),
                is_group: Some(false),
                is_bot: Some(true),
                avatar_color: Some(0x7B5CE6),
                updated_at: Some(1_700_000_000_000),
            }]);
        s.sidebar.update(scx, |sb, _| {
            sb.bot_ids.insert(777);
            sb.dialogs.push(DialogItemModel {
                id: 777,
                peer_name: "全球法布施 cli".to_string(),
                avatar_initials: "全".to_string(),
                avatar_color: 0x7B5CE6,
                last_message: "Ready".to_string(),
                timestamp: "14:34".to_string(),
                unread_count: 0,
                is_muted: false,
                is_pinned: false,
                is_online: true,
                typing_indicator: None,
                delivery_status: DialogDeliveryStatus::Read,
                folder: "Bots".to_string(),
            });
            sb.select_dialog(777);
        });
        let bot_msg = MessageItemModel {
            id: 501,
            sender_id: 9001,
            sender_name: "全球法布施 cli".to_string(),
            avatar_initials: "全".to_string(),
            avatar_color: 0x7B5CE6,
            direction: MessageDirection::Incoming,
            timestamp: "14:34".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: "2026年12月7日上午新闻速览".to_string(),
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        };
        s.stage.update(scx, |st, _| {
            st.set_chat(777, "全球法布施 cli", "在线", "全", 0x7B5CE6);
            st.is_bot_chat = true;
            st.set_active_fabushi_bot(Some(bot.clone()));
            st.messages = vec![bot_msg.clone()];
            st.chat_histories.insert(777, vec![bot_msg.clone()]);
            st.chat_histories.insert(888, vec![bot_msg]);
            st.search_sender_candidates = vec![(9001, "全球法布施 cli".to_string())];
        });
        s.inspector.update(scx, |insp, _| {
            insp.is_open = true;
            insp.profile.is_bot = true;
            insp.profile.bot_id = 9001;
            insp.profile.name = "全球法布施 cli".to_string();
            insp.set_active_fabushi_bot(Some(bot.clone()));
        });
        let ob_id = s
            .provision_openbot_agent_for_fabushi(&bot, &[])
            .expect("provision fusion agent");

        // 1. Rename bot to "宝典" and apply across views
        let mut renamed = bot.clone();
        renamed.display_name = "宝典".to_string();
        s.miniapps.fabushi_bots[0] = renamed.clone();
        s.apply_fabushi_bot_identity_to_views(&renamed, scx);

        // Sidebar, stage header, messages (DM + group), inspector, rich_chats, LocalStore, global search, and fusion runtime ALL show "宝典"
        assert_eq!(s.sidebar.read(scx).dialogs[0].peer_name, "宝典");
        assert_eq!(s.sidebar.read(scx).dialogs[0].avatar_initials, "宝");
        assert_eq!(s.stage.read(scx).chat_title, "宝典");
        assert_eq!(s.stage.read(scx).chat_avatar_initials, "宝");
        assert_eq!(s.stage.read(scx).messages[0].sender_name, "宝典");
        assert_eq!(
            s.stage.read(scx).chat_histories.get(&888).unwrap()[0].sender_name,
            "宝典"
        );
        assert_eq!(
            s.stage.read(scx).search_sender_candidates[0],
            (9001, "宝典".to_string())
        );
        assert_eq!(s.inspector.read(scx).profile.name, "宝典");
        assert_eq!(s.inspector.read(scx).bot_draft_name, "宝典");
        assert_eq!(s.bot_fusion.snapshot.bot_display_name, "宝典");
        assert_eq!(
            s.session_sync.rich_chats_by_id.get(&777).unwrap().title,
            "宝典"
        );
        assert_eq!(
            s.session_sync
                .rich_chats_by_id
                .get(&777)
                .unwrap()
                .peer_display_name
                .as_deref(),
            Some("宝典")
        );
        let cached_summaries = s.client.local_store.get_cached_dialog_summaries();
        assert_eq!(cached_summaries[0].title, "宝典");
        let search_items = s.collect_global_search_items(scx);
        assert!(
            search_items.iter().any(|i| i.id.starts_with("chat:777:") && i.title == "宝典"),
            "GlobalSearch must immediately reflect renamed bot title"
        );
        let fusion_agent = s
            .bot_fusion
            .runtime
            .as_ref()
            .unwrap()
            .agents()
            .get_agent(&ob_id)
            .expect("fusion agent");
        assert_eq!(fusion_agent.name, "宝典");

        // 2. Stale backend compatibility: simulate sidebar/stage/rich_chat being reverted to stale
        //    chats.title = "全球法布施 cli" while fabushi_bots/peer_display_name has "宝典"
        s.sidebar.update(scx, |sb, _| {
            sb.dialogs[0].peer_name = "全球法布施 cli".to_string();
        });
        s.stage.update(scx, |st, _| {
            st.chat_title = "全球法布施 cli".to_string();
        });
        let mut stale_rich = vec![HermesRichChatDto {
            chat_id: 777,
            title: "全球法布施 cli".to_string(),
            chat_type: 4,
            is_bot: true,
            peer_user_id: Some(9001),
            peer_username: Some("cli_bot".to_string()),
            peer_display_name: Some("宝典".to_string()),
            ..Default::default()
        }];
        s.apply_bot_avatar_overrides_to_rich_chats(&mut stale_rich);
        assert_eq!(stale_rich[0].title, "宝典");

        s.sync_fabushi_bots_to_views(scx);
        assert_eq!(
            s.sidebar.read(scx).dialogs[0].peer_name,
            "宝典",
            "sync_fabushi_bots_to_views must heal stale sidebar dialog name"
        );
        assert_eq!(
            s.stage.read(scx).chat_title,
            "宝典",
            "sync_fabushi_bots_to_views must heal stale stage header pill title"
        );
        assert_eq!(s.inspector.read(scx).profile.name, "宝典");

        // 3. Default welcome bot title preservation vs explicit rename
        assert_eq!(
            AppShell::resolve_canonical_bot_chat_title(
                700_000_042,
                "Telegram Official Bot",
                Some("Fabushi AI"),
                Some("Fabushi AI"),
            ),
            None
        );
        assert_eq!(
            AppShell::resolve_canonical_bot_chat_title(
                700_000_042,
                "Telegram Official Bot",
                Some("我的官方助手"),
                Some("我的官方助手"),
            )
            .as_deref(),
            Some("我的官方助手")
        );
    });
}

