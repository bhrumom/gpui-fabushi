use gpui_telegram_client::ChatSummary;
use gpui_telegram_client::net::hermes_client::{
    HermesApprovalDto, HermesCommandDescriptor, HermesCronJobDto, HermesHeartbeatConfigDto,
    HermesHonchoStateDto, HermesInlineButtonDto, HermesKanbanBoardDto, HermesKanbanCardDto,
    HermesMemoryEntryDto, HermesMemoryStateDto, HermesProviderConfigDto, HermesRichMessageDto,
    HermesSessionDto, HermesSessionExportResponse, HermesSkillDto, HermesSoulDto, HermesStatusDto,
    HermesTerminalProcessDto, HermesUsageSummaryDto,
};
use gpui_telegram_desktop::views::app_shell::shell_truth::{
    apply_authoritative_chat_list, decode_inline_keyboard_json, derive_initials,
    hermes_keyboard_to_stage, overlay_rich_message_metadata, select_authoritative_dialog,
};
use gpui_telegram_desktop::views::canonical_composer::extract_context_reference_badges;
use gpui_telegram_desktop::views::global_tasks_workspace::{
    StudioInputTarget, TasksWorkspaceAction, TasksWorkspaceTab, default_28_hermes_toolsets,
};
use gpui_telegram_desktop::views::stage::cards::{
    DeliveryStatus, InlineButtonType, MessageContent, MessageDirection, MessageItemModel,
};
use gpui_telegram_desktop::views::{
    CanonicalComposer, ChatSidebar, ContextInspector, ConversationStage, GlobalTasksWorkspace,
};
use serde_json::json;
use std::path::PathBuf;

fn desktop_src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

#[test]
fn test_derive_initials_numeric_unicode_and_profile_inspector_sync() {
    // Regression: numeric chat title "23" previously yielded "?"
    assert_eq!(derive_initials("23"), "23");
    assert_eq!(derive_initials("404"), "40");
    // Unicode CJK titles
    assert_eq!(derive_initials("大乘"), "大");
    assert_eq!(derive_initials("Rust Core"), "RC");
    assert_eq!(derive_initials("   "), "");

    let mut sidebar = ChatSidebar::new();
    let mut stage = ConversationStage::new();
    let mut inspector = ContextInspector::new();

    let chats = vec![ChatSummary {
        chat_id: 23,
        title: "23".to_string(),
        chat_type: 4,
        last_message: Some("Ready".to_string()),
        unread_count: 1,
        is_group: Some(false),
        is_bot: Some(true),
        avatar_color: Some(0x2AABEE),
        updated_at: Some(1_700_000_000_000),
    }];
    let selected = apply_authoritative_chat_list(&mut sidebar, &mut stage, &mut inspector, &chats);
    assert_eq!(selected, None);
    assert_eq!(sidebar.dialogs.len(), 1);
    assert_eq!(sidebar.dialogs[0].folder, "Bots");
    assert_eq!(sidebar.dialogs[0].avatar_initials, "23");

    assert!(select_authoritative_dialog(
        &mut sidebar,
        &mut stage,
        &mut inspector,
        23,
    ));
    assert_eq!(stage.chat_title, "23");
    assert_eq!(stage.chat_avatar_initials, "23");
    assert_eq!(inspector.profile.name, "23");
    assert_eq!(inspector.profile.avatar_initials, "23");
    assert_eq!(inspector.profile.status, "");

    inspector.set_peer("23", "Custom Fabushi persona", "23", 0x2AABEE);
    inspector.sync_profile_details(
        "@custom_ai_bot".to_string(),
        String::new(),
        "Fabushi AI Bot".to_string(),
        None,
        vec![("Engine".to_string(), "fabushi-agent".to_string())],
    );
    assert_eq!(inspector.profile.username, "@custom_ai_bot");
    assert_eq!(inspector.profile.status, "Fabushi AI Bot");
    assert_eq!(inspector.profile.bio, "Custom Fabushi persona");
    assert_eq!(
        inspector.profile.facts,
        vec![("Engine".to_string(), "fabushi-agent".to_string())]
    );
}

#[test]
fn test_rich_message_overlay_resolves_peer_identity_and_preserves_bot_keyboard() {
    let mut models = vec![MessageItemModel {
        id: 501,
        sender_id: 777_001,
        sender_name: "User 777001".to_string(),
        avatar_initials: "U7".to_string(),
        avatar_color: 0x2AABEE,
        direction: MessageDirection::Incoming,
        timestamp: "14:20".to_string(),
        delivery_status: DeliveryStatus::Sent,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::Text {
            text: "你好，我已经准备好协助你。".to_string(),
            is_edited: false,
        },
        bot_keyboard: None,
        is_pinned: false,
    }];

    let rich = vec![HermesRichMessageDto {
        message_id: 501,
        chat_id: 23,
        sender_id: 777_001,
        sender_name: Some("Kestrel AI".to_string()),
        sender_initials: Some("KA".to_string()),
        is_bot_sender: true,
        text: "你好，我已经准备好协助你。".to_string(),
        content: None,
        date_ms: Some(1_700_000_000_000),
        reply_to: None,
        is_outgoing: Some(false),
        inline_keyboard: Some(vec![vec![
            HermesInlineButtonDto {
                text: "Launch Talk Mode".to_string(),
                callback_data: Some("talk:start".to_string()),
                url: None,
                web_app_url: None,
            },
            HermesInlineButtonDto {
                text: "Remote Computer".to_string(),
                callback_data: Some("cua:open".to_string()),
                url: None,
                web_app_url: None,
            },
        ]]),
        bot_keyboard: None,
    }];

    overlay_rich_message_metadata(&mut models, &rich);
    assert_eq!(models[0].sender_name, "Kestrel AI");
    assert_ne!(models[0].sender_name, "Peer");
    assert_eq!(models[0].avatar_initials, "KA");
    assert_ne!(models[0].avatar_initials, "PR");

    let kb = models[0]
        .bot_keyboard
        .as_ref()
        .expect("bot_keyboard preserved after rich overlay");
    assert_eq!(kb.len(), 1);
    assert_eq!(kb[0].len(), 2);
    assert_eq!(kb[0][0].text, "Launch Talk Mode");
    assert_eq!(
        kb[0][0].button_type,
        InlineButtonType::Callback("talk:start".to_string())
    );
    assert_eq!(kb[0][1].text, "Remote Computer");
    assert_eq!(
        kb[0][1].button_type,
        InlineButtonType::Callback("cua:open".to_string())
    );

    // JSON keyboard decode + URL / WebApp conversions
    let decoded = decode_inline_keyboard_json(&json!([[
        { "text": "Docs", "url": "https://example.com/docs" },
        { "text": "Mini App", "web_app_url": "https://example.com/app" }
    ]]))
    .expect("json inline keyboard decodes");
    assert_eq!(
        decoded[0][0].button_type,
        InlineButtonType::Url("https://example.com/docs".to_string())
    );
    assert_eq!(
        decoded[0][1].button_type,
        InlineButtonType::WebApp("https://example.com/app".to_string())
    );

    let converted = hermes_keyboard_to_stage(&[vec![HermesInlineButtonDto {
        text: "Run /help".to_string(),
        callback_data: Some("/help".to_string()),
        url: None,
        web_app_url: None,
    }]])
    .expect("hermes keyboard converts");
    assert_eq!(
        converted[0][0].button_type,
        InlineButtonType::Callback("/help".to_string())
    );
}

#[test]
fn test_canonical_composer_slash_autocomplete_and_context_badges() {
    let mut composer = CanonicalComposer::new();
    assert!(!composer.hermes_slash_enabled);
    composer.hermes_slash_enabled = true;
    assert!(
        composer.hermes_commands.len() >= 50,
        "Expected 50+ Hermes slash command autocomplete entries, got {}",
        composer.hermes_commands.len()
    );
    for required in [
        "/help",
        "/memory",
        "/soul",
        "/kanban",
        "/cron",
        "/goal",
        "/moa",
        "/skills",
        "/toolsets",
        "/rollback",
        "/undo",
        "/yolo",
        "/talk",
        "/export",
    ] {
        assert!(
            composer
                .hermes_commands
                .iter()
                .any(|c| c.slash_name == required),
            "Missing Hermes command {required} in CanonicalComposer"
        );
    }

    // Typing slash query opens autocomplete & matches
    composer.set_text("/mem");
    composer.ime_machine.cursor_index = composer.text().len();
    composer.sync_autocomplete();
    assert!(composer.hermes_ac_visible);
    assert!(
        composer
            .hermes_ac_matches
            .iter()
            .any(|c| c.slash_name == "/memory")
    );

    // Keyboard navigation and completion
    assert!(composer.handle_hermes_autocomplete_nav("down", false));
    assert!(composer.handle_hermes_autocomplete_nav("up", false));
    assert!(composer.handle_hermes_autocomplete_nav("tab", false));
    assert!(!composer.hermes_ac_visible);
    assert!(composer.text().starts_with("/"));

    // Escape hides popup cleanly
    composer.set_text("/kan");
    composer.ime_machine.cursor_index = composer.text().len();
    composer.sync_autocomplete();
    assert!(composer.hermes_ac_visible);
    assert!(composer.handle_hermes_autocomplete_nav("escape", false));
    assert!(!composer.hermes_ac_visible);

    // Custom server descriptor sync replaces command table cleanly
    composer.set_hermes_commands(vec![HermesCommandDescriptor {
        name: "kanban".to_string(),
        slash_name: "/kanban".to_string(),
        aliases: vec!["board".to_string()],
        syntax: "/kanban [list|add]".to_string(),
        category: "tasks".to_string(),
        description: "Manage Kanban boards".to_string(),
        accepts_args: true,
    }]);
    composer.set_text("/boa");
    composer.ime_machine.cursor_index = composer.text().len();
    composer.sync_autocomplete();
    assert!(composer.hermes_ac_visible);

    // @file / @dir / @diff / @url context badges
    let badges = extract_context_reference_badges(
        "Check @file:src/main.rs, @dir:crates/agent, @diff and @url:https://hermes.local/spec",
    );
    assert_eq!(badges.len(), 4);
    assert_eq!(badges[0].0, "FILE");
    assert_eq!(badges[1].0, "DIR");
    assert_eq!(badges[2].0, "GIT");
    assert_eq!(badges[3].0, "URL");
}

#[test]
fn test_global_tasks_workspace_6_hermes_studio_tabs_and_state_sync() {
    let default_toolsets = default_28_hermes_toolsets();
    assert_eq!(default_toolsets.len(), 28);

    let mut ws = GlobalTasksWorkspace::new();
    assert_eq!(ws.toolsets.len(), 28);
    assert_eq!(ws.status_summary.toolsets_count, 28);
    assert_eq!(ws.status_summary.tools_count, 58);

    let tab_cases = [
        (TasksWorkspaceTab::Tasks, 0usize),
        (TasksWorkspaceTab::Skills, 1usize),
        (TasksWorkspaceTab::MemorySoul, 2usize),
        (TasksWorkspaceTab::McpTools, 3usize),
        (TasksWorkspaceTab::Cron, 4usize),
        (TasksWorkspaceTab::Sessions, 5usize),
    ];
    for (tab, expected_idx) in tab_cases {
        ws.set_tab(tab);
        assert_eq!(ws.tab, tab);
        assert_eq!(ws.active_tab, expected_idx);
    }
    ws.set_tab(TasksWorkspaceTab::Approvals);
    assert_eq!(ws.tab, TasksWorkspaceTab::Approvals);
    assert_eq!(ws.active_tab, 0);

    ws.sync_studio_status(HermesStatusDto {
        healthy: true,
        engine: "fabushi-agent".to_string(),
        active_model: "claude-sonnet-4".to_string(),
        active_provider: "anthropic".to_string(),
        api_mode: "anthropic_messages".to_string(),
        toolsets_count: 28,
        tools_count: 58,
        skills_count: 3,
        cron_count: 2,
        sessions_count: 4,
        pending_approvals_count: 1,
        heartbeat_enabled: true,
        ..Default::default()
    });
    assert_eq!(ws.active_api_mode, "anthropic_messages");

    ws.sync_kanban_boards(vec![HermesKanbanBoardDto {
        board_id: "b1".to_string(),
        name: "Hermes Sprint".to_string(),
        columns: vec!["Backlog".into(), "Doing".into(), "Done".into()],
        cards: vec![HermesKanbanCardDto {
            card_id: "c1".to_string(),
            board_id: "b1".to_string(),
            title: "Wire Studio".to_string(),
            description: "Wire Hermes Studio panels".to_string(),
            column: "Doing".to_string(),
            priority: "high".to_string(),
            assigned_agent: Some("hermes".to_string()),
            position: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
        }],
        created_at_ms: 1,
    }]);
    assert_eq!(ws.active_board_id, "b1");

    ws.sync_hermes_approvals(vec![HermesApprovalDto {
        approval_id: "apr_1".to_string(),
        session_id: "s1".to_string(),
        tool_name: "terminal".to_string(),
        command_preview: "cargo check".to_string(),
        risk_level: "caution".to_string(),
        reason: "Confirmation needed".to_string(),
        status: "pending".to_string(),
        created_at_ms: 1,
        decided_at_ms: None,
    }]);
    assert_eq!(ws.hermes_approvals.len(), 1);

    ws.sync_skills(vec![HermesSkillDto {
        name: "wal-audit".to_string(),
        description: "Audits SQLite WAL".to_string(),
        category: "user".to_string(),
        content: "# WAL Audit".to_string(),
        enabled: true,
        approved: true,
        security_status: "safe".to_string(),
        tags: vec!["sqlite".into()],
        updated_at_ms: 1,
    }]);
    assert_eq!(ws.selected_skill_name.as_deref(), Some("wal-audit"));

    ws.sync_memory_state(HermesMemoryStateDto {
        entries: vec![HermesMemoryEntryDto {
            id: "mem_0".into(),
            key: "mem_0".into(),
            content: "Keep debug=0".into(),
            category: "memory".into(),
            scope: "memory".into(),
            char_count: 12,
            updated_at_ms: 1,
        }],
        memory_markdown: "Keep debug=0".into(),
        user_markdown: "Prefers Rust".into(),
        total_chars: 12,
        char_limit: 2200,
    });
    assert_eq!(ws.memory_edit_draft, "Keep debug=0");
    assert_eq!(ws.user_edit_draft, "Prefers Rust");

    ws.sync_soul_state(HermesSoulDto {
        bot_id: None,
        chat_id: None,
        persona_name: "Kestrel".into(),
        content: "Zero legacy persona".into(),
        system_prompt: None,
        welcome_message: None,
        model: Some("claude-sonnet-4".into()),
        updated_at_ms: 1,
    });
    assert_eq!(ws.soul_persona_draft, "Kestrel");

    ws.sync_honcho_state(HermesHonchoStateDto {
        enabled: true,
        peer_name: Some("Alice".into()),
        session_notes: Vec::new(),
        profile_summary: "Systems engineer".into(),
        updated_at_ms: 1,
    });
    assert!(ws.honcho_state.enabled);

    ws.sync_terminal_processes(vec![HermesTerminalProcessDto {
        process_id: "proc_1".into(),
        session_id: Some("s1".into()),
        command: "cat".into(),
        status: "running".into(),
        pid: Some(4242),
        exit_code: None,
        started_at_ms: 1,
        output_tail: Some("ready".into()),
    }]);
    assert_eq!(ws.terminal_processes.len(), 1);

    ws.sync_cron_jobs(vec![HermesCronJobDto {
        job_id: "cron_1".into(),
        name: "Nightly".into(),
        schedule: "0 2 * * *".into(),
        prompt: "Summarize".into(),
        chat_id: Some(23),
        bot_id: None,
        enabled: true,
        last_run_ms: None,
        next_run_ms: Some(2),
        last_status: None,
    }]);
    ws.sync_heartbeat(HermesHeartbeatConfigDto {
        enabled: true,
        interval_secs: 600,
        chat_id: Some(23),
        bot_id: None,
        prompt: "Check tasks".into(),
        last_beat_ms: None,
    });
    assert_eq!(ws.cron_jobs.len(), 1);
    assert!(ws.heartbeat.enabled);

    ws.sync_sessions(vec![HermesSessionDto {
        session_id: "s1".into(),
        chat_id: Some(23),
        bot_id: None,
        title: Some("Primary".into()),
        model: "claude-sonnet-4".into(),
        provider: "anthropic".into(),
        parent_session_id: None,
        branch_name: None,
        message_count: 4,
        token_count: 100,
        created_at_ms: 1,
        updated_at_ms: 2,
    }]);
    ws.sync_session_search_hits(vec![json!({ "session_id": "s1", "snippet": "Primary" })]);
    ws.sync_session_export(HermesSessionExportResponse {
        session_id: "s1".into(),
        format: "sharegpt".into(),
        content: "{\"conversations\":[]}".into(),
        exported_at_ms: 2,
    });
    ws.sync_providers(vec![HermesProviderConfigDto {
        provider_id: "openai".into(),
        name: "OpenAI".into(),
        api_mode: "codex_responses".into(),
        base_url: None,
        default_model: "gpt-5".into(),
        models: vec!["gpt-5".into()],
        enabled: true,
        has_api_key: true,
        is_active: true,
    }]);
    ws.sync_usage_summary(HermesUsageSummaryDto {
        total_turns: 5,
        prompt_tokens: 500,
        completion_tokens: 300,
        total_tokens: 800,
        estimated_cost_usd: 0.02,
        tool_calls: 2,
        by_model: Vec::new(),
        ..Default::default()
    });
    assert_eq!(ws.active_api_mode, "codex_responses");
    assert_eq!(ws.subagent_lineage.len(), 1);

    // Interactive input emission
    ws.active_input = StudioInputTarget::NewTask;
    ws.task_draft = "Audit WAL lock".to_string();
    assert!(ws.apply_text_key_to_active_input("enter", None));
    assert_eq!(
        ws.take_action(),
        Some(TasksWorkspaceAction::CreateTask(
            "Audit WAL lock".to_string()
        ))
    );
}

#[test]
fn test_desktop_bot_call_inline_routing_and_zero_legacy_persona_contract() {
    let root = desktop_src_root();
    let stage_actions_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_stage_actions.rs")).unwrap();
    let calls_rtc_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_calls_rtc.rs")).unwrap();

    let mut shell_paths = vec![root.join("views/shell.rs")];
    let mut app_shell_paths: Vec<_> = std::fs::read_dir(root.join("views/app_shell"))
        .expect("Failed to read views/app_shell")
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("shell_") && n.ends_with(".rs"))
                .unwrap_or(false)
        })
        .collect();
    app_shell_paths.sort();
    assert!(
        !app_shell_paths.is_empty(),
        "Expected views/app_shell/shell_*.rs files"
    );
    shell_paths.extend(app_shell_paths);

    let mut all_shell_src = String::new();
    for path in &shell_paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("shell");
        let src = std::fs::read_to_string(path).unwrap();
        assert!(
            !src.contains("大乘 AI 助手"),
            "{name} must never hardcode legacy persona string"
        );
        assert!(
            !src.contains("\"PR\".to_string()"),
            "{name} must never hardcode fallback PR initials"
        );
        all_shell_src.push('\n');
        all_shell_src.push_str(&src);
    }

    let studio_paths = vec![root.join("views/global_tasks_workspace.rs")];
    for path in studio_paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("studio");
        let src = std::fs::read_to_string(&path).unwrap();
        assert!(
            !src.contains("大乘 AI 助手"),
            "{name} must never hardcode legacy persona string"
        );
    }

    // Incoming NewMessage uses resolve_incoming_sender_identity rather than hardcoded Peer/PR
    assert!(all_shell_src.contains("resolve_incoming_sender_identity"));
    assert!(!all_shell_src.contains("\"PR\".to_string()"));

    // Bot inline callback + TopBar AI Bot call route through Hermes call/Talk/CUA handlers
    assert!(stage_actions_src.contains("execute_hermes_inline_callback"));
    assert!(calls_rtc_src.contains("pub fn is_chat_bot"));
    assert!(calls_rtc_src.contains("pub fn is_active_chat_bot"));
    assert!(calls_rtc_src.contains("pub fn current_peer_user_id"));
    assert!(
        calls_rtc_src.contains("hermes_call_invite")
            || stage_actions_src.contains("hermes_call_invite")
    );
}

#[test]
fn test_rich_text_multiline_and_cjk_inline_wrapping_regression() {
    use gpui_telegram_desktop::views::stage::{
        EntityKind, RichBlock, RichEntity, parse_rich_blocks, split_wrappable_inline_tokens,
    };

    let sample = "你好！我是 1 (@1_bot).\n\n你可以做什么\n使用 `read file <path>` 查看文件";
    let blocks = parse_rich_blocks(sample, &[]);

    assert!(
        blocks.len() >= 4,
        "expected line-per-block paragraphs, got {blocks:?}"
    );
    for block in &blocks {
        if let RichBlock::Paragraph(segs) = block {
            for seg in segs {
                assert!(
                    !seg.text.contains('\n') && !seg.text.contains('\r'),
                    "paragraph segment must not contain embedded newlines: {:?}",
                    seg.text
                );
            }
        }
    }

    let first_line = match &blocks[0] {
        RichBlock::Paragraph(segs) => segs,
        other => panic!("expected Paragraph first block, got {other:?}"),
    };
    assert!(
        first_line
            .iter()
            .any(|s| s.flags.mention.as_deref() == Some("@1_bot")),
        "expected @1_bot mention in first paragraph line: {first_line:?}"
    );
    assert!(
        first_line.last().map(|s| s.text.as_str()) == Some(")."),
        "expected trailing ').' to stay on first paragraph line: {first_line:?}"
    );

    // Explicit UTF-16 entity parsing must also split lines without embedded newlines
    let explicit_sample = "第一行 (@1_bot).\n\n第二行 你可以做什么";
    let utf16_len = explicit_sample.encode_utf16().count();
    let mention_utf16_offset = "第一行 (".encode_utf16().count();
    let explicit_entities = vec![RichEntity {
        offset_utf16: mention_utf16_offset,
        length_utf16: "@1_bot".encode_utf16().count(),
        kind: EntityKind::Mention,
    }];
    assert!(utf16_len > mention_utf16_offset);
    let explicit_blocks = parse_rich_blocks(explicit_sample, &explicit_entities);
    assert_eq!(
        explicit_blocks.len(),
        3,
        "expected 2 content lines + 1 blank spacer, got {explicit_blocks:?}"
    );
    for block in &explicit_blocks {
        if let RichBlock::Paragraph(segs) = block {
            for seg in segs {
                assert!(!seg.text.contains('\n') && !seg.text.contains('\r'));
            }
        }
    }

    // CJK wrapping keeps closing punctuation glued to preceding token and strips newlines
    let tokens = split_wrappable_inline_tokens("我可以帮你执行。\n(Session turns: 3)");
    assert!(
        tokens
            .iter()
            .all(|t| !t.contains('\n') && !t.contains('\r'))
    );
    assert!(
        tokens.iter().any(|t| t == "行。"),
        "closing punctuation should attach to preceding CJK character: {tokens:?}"
    );
}

#[test]
fn test_markdown_heading_divider_list_blockquote_and_link_parsing() {
    use gpui_telegram_desktop::views::stage::{
        RichBlock, parse_rich_blocks, plain_text_of_segments,
    };

    let sample = concat!(
        "### 2. 💻 本地电脑控制\n",
        "- **文件与目录操作**: 查看日志 (`free -h`)\n",
        "> 💡 **关于安装 Hermes**: 说明文本\n",
        "---\n",
        "参考 [NousResearch](https://github.com/NousResearch/hermes-agent) 项目"
    );
    let blocks = parse_rich_blocks(sample, &[]);

    assert!(matches!(
        blocks.first(),
        Some(RichBlock::Heading { level: 3, .. })
    ));
    if let RichBlock::Heading { segments, .. } = &blocks[0] {
        assert_eq!(plain_text_of_segments(segments), "2. 💻 本地电脑控制");
    }

    match &blocks[1] {
        RichBlock::ListItem {
            bullet, segments, ..
        } => {
            assert_eq!(bullet, "•");
            assert!(
                segments
                    .iter()
                    .any(|s| s.flags.bold && s.text.contains("文件与目录操作"))
            );
            assert!(segments.iter().any(|s| s.flags.code && s.text == "free -h"));
        }
        other => panic!("expected ListItem block, got {other:?}"),
    }

    match &blocks[2] {
        RichBlock::Blockquote { lines, .. } => {
            assert_eq!(lines.len(), 1);
            assert!(
                lines[0]
                    .iter()
                    .any(|s| s.flags.bold && s.text == "关于安装 Hermes"),
                "expected bold segment inside blockquote without literal asterisks: {lines:?}"
            );
            assert!(!plain_text_of_segments(&lines[0]).contains("**"));
        }
        other => panic!("expected Blockquote block, got {other:?}"),
    }

    assert!(matches!(blocks.get(3), Some(RichBlock::Divider)));

    match &blocks[4] {
        RichBlock::Paragraph(segs) => {
            assert!(
                segs.iter().any(|s| {
                    s.text == "NousResearch"
                        && s.flags.link_url.as_deref()
                            == Some("https://github.com/NousResearch/hermes-agent")
                }),
                "expected parsed markdown link segment: {segs:?}"
            );
        }
        other => panic!("expected Paragraph block with link, got {other:?}"),
    }
}

#[test]
fn test_miniapp_defers_native_load_handles_nav_failure_fragment_reload_and_web_app_action() {
    use gpui_telegram_desktop::components::bots::bot_attach_web_view::{
        BotAttachWebView, BotWebViewPendingAction, is_same_document_fragment_change,
    };
    use gpui_telegram_proto::miniapp_contracts::{
        BotRegistryEntry, MiniAppEntry, MiniAppInitDataDto, MiniAppLaunchContext,
        MiniAppUiSchema, MiniAppWebMcpCommand,
    };

    let mut view = BotAttachWebView::new();
    view.set_server_base_url("https://connect.ombhrum.com");
    view.bot_username = "fabushi_bot".to_string();
    view.launching_short_name = "fabushi".to_string();
    view.is_loading = true;
    view.is_floating_pip = true;
    view.disclaimer_accepted = true;

    // 1. Must NOT load native WKWebView prematurely while /launch is still in flight (empty tgWebAppData).
    assert!(
        !view.should_load_native_webview_url(),
        "must defer native WKWebView load while /launch is in flight"
    );

    // 2. Fragment-only URL changes on the same document must be detected so macOS forces reload.
    assert!(is_same_document_fragment_change(
        "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi#tgWebAppData=&tgWebAppVersion=8.0",
        "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi#tgWebAppData=signed_123&tgWebAppVersion=8.0"
    ));
    assert!(!is_same_document_fragment_change(
        "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi#tgWebAppData=signed_123",
        "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi#tgWebAppData=signed_123"
    ));
    assert!(!is_same_document_fragment_change(
        "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi",
        "https://miniapps.example/fabushi"
    ));

    // 3. Loading real launch_context unlocks native WebView loading with signed initData.
    let ctx = MiniAppLaunchContext {
        app: MiniAppEntry {
            app_id: "app_fabushi".to_string(),
            bot_user_id: 9001,
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            title: "全球法布施".to_string(),
            web_url: "https://miniapps.example/".to_string(),
            app_tos_accepted: true,
            is_installed: true,
            ui_schema: MiniAppUiSchema::default(),
            ..Default::default()
        },
        companion_bot: BotRegistryEntry {
            bot_user_id: 9001,
            username: "fabushi_bot".to_string(),
            display_name: "全球法布施".to_string(),
            ..Default::default()
        },
        companion_chat_id: 42,
        source_chat_id: Some(42),
        launch_mode: Default::default(),
        start_param: None,
        init_data: MiniAppInitDataDto {
            raw_query_string: "user=%7B%22id%22%3A1%7D&hash=deadbeef".to_string(),
            ..Default::default()
        },
        cloud_storage: Vec::new(),
        state_json: serde_json::json!({}),
    };
    view.load_context(ctx);
    assert!(view.should_load_native_webview_url());
    let resolved = view.resolved_webview_url();
    assert!(
        resolved.contains("tgWebAppData=user%3D") && resolved.contains("hash%3Ddeadbeef"),
        "expected signed tgWebAppData fragment, got: {resolved}"
    );

    // 4. Native navigation failure records last_load_error, disables focus, and immediately fails queued WebMCP commands.
    view.pending_webmcp_queue.push_back(MiniAppWebMcpCommand {
        request_id: "req_nav_fail_1".to_string(),
        app_id: Some("com.fabushi.global-dharma".to_string()),
        bot_username: "fabushi_bot".to_string(),
        short_name: "fabushi".to_string(),
        chat_id: 42,
        bot_user_id: 9001,
        app_title: "全球法布施".to_string(),
        operation: "call_tool".to_string(),
        tool_name: Some("fabushi_send_dharma".to_string()),
        resource_uri: None,
        arguments: serde_json::json!({ "sutra": "金刚经" }),
        status_message: None,
    });
    view.handle_native_navigation_failed(
        "https://miniapps.example/",
        "The Internet connection appears to be offline.",
    );
    assert!(view.last_load_error.as_deref().is_some_and(|e| e.contains("offline")));
    assert!(!view.allows_native_webview_keyboard_focus());
    assert!(view.pending_webmcp_queue.is_empty());
    let actions = view.take_pending_actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        BotWebViewPendingAction::WebMcpResponseReady(resp)
            if resp.request_id == "req_nav_fail_1"
                && !resp.ok
                && resp.error.as_deref().is_some_and(|e| e.contains("offline"))
    )));

    // 5. web_app_ready clears last_load_error, and web_app_action queues SendAppAction for schema Mini Apps.
    view.handle_bridge_event("web_app_ready", "{}");
    assert!(view.last_load_error.is_none());
    view.handle_bridge_event(
        "web_app_action",
        r#"{"action_type":"main_button_click","widget_id":"w1","value":"ok"}"#,
    );
    let actions2 = view.take_pending_actions();
    assert!(actions2.iter().any(|a| matches!(
        a,
        BotWebViewPendingAction::SendAppAction { bot_username, short_name, req }
            if bot_username == "fabushi_bot"
                && short_name == "fabushi"
                && req.action_type == "main_button_click"
                && req.widget_id.as_deref() == Some("w1")
    )));

    // 6. Source invariants across macOS WKWebView host, chrome overlays, PiP status sync, and Caddy CSP.
    let root = desktop_src_root();
    let wk_src = std::fs::read_to_string(root.join("components/bots/macos_wkwebview.rs")).unwrap();
    assert!(wk_src.contains("pub fn reload_or_load_url"));
    assert!(wk_src.contains("pub fn drain_miniapp_events"));
    assert!(wk_src.contains("is_same_document_fragment_change"));
    assert!(wk_src.contains("NSWindowAbove"));
    assert!(wk_src.contains("d.direction === 'host_to_app'"));

    let chrome_src =
        std::fs::read_to_string(root.join("components/bots/webview_chrome_render.rs")).unwrap();
    assert!(chrome_src.contains("miniapp-pip-reload-btn"));
    assert!(chrome_src.contains("miniapp-sheet-reload-btn"));

    let overlays_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_overlays_render.rs")).unwrap();
    assert!(overlays_src.contains("b_un_expand"));
    assert!(overlays_src.contains("w.last_load_error.is_some()"));

    let bots_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_miniapps_bots.rs")).unwrap();
    assert!(bots_src.contains("ps.active_tool = None;"));

    let repo_root = root.parent().unwrap().parent().unwrap().parent().unwrap();
    let caddy = std::fs::read_to_string(repo_root.join("deploy/Caddyfile")).unwrap();
    assert!(
        caddy.contains("'wasm-unsafe-eval'"),
        "deploy/Caddyfile CSP must permit WebAssembly in WebKit/Safari"
    );
}

#[test]
fn test_webmcp_auto_launch_and_foreground_activation_invariants() {
    use gpui_telegram_client::net::ws_transport::WS_HEARTBEAT_PING_INTERVAL;
    use std::time::Duration;

    // 1. Client WS keepalive ping must stay safely below 60s inactivity/proxy limits.
    assert!(
        WS_HEARTBEAT_PING_INTERVAL < Duration::from_secs(60),
        "WS_HEARTBEAT_PING_INTERVAL ({WS_HEARTBEAT_PING_INTERVAL:?}) must be < 60s"
    );

    let root = desktop_src_root();

    // 2. shell_miniapp_catalog.rs invariants:
    //    - fail_local_webmcp_waiters_for_commands also notifies server via send_webmcp_result
    //    - launch_miniapp_for_webmcp always brings matched tab to foreground & forwards start_param
    //    - launch_miniapp_with_url_inner preserves disclaimer_accepted after load_context for AI launches
    let catalog_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_miniapp_catalog.rs")).unwrap();
    assert!(catalog_src.contains("self.client.send_webmcp_result(MiniAppWebMcpResponse"));
    assert!(catalog_src.contains("let auto_accept_disclaimer ="));
    assert!(catalog_src.contains("self.dock_floating_window_to_side_panel(&win_id, cx)"));
    assert!(catalog_src.contains("w.probe_webmcp_ready();"));

    // 3. shell_floating_tabs.rs & shell_bot_fusion.rs invariants:
    //    - find_miniapp_entity_for_target skips dead/closed entities and supports fapp_matches_miniapp
    //    - closing side-panel tab or floating window drains & fails pending WebMCP commands
    let float_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_floating_tabs.rs")).unwrap();
    assert!(float_src.contains("fapp_matches_miniapp("));
    assert!(float_src.contains("take_pending_webmcp_commands()"));

    let fusion_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_bot_fusion.rs")).unwrap();
    assert!(fusion_src.contains("take_pending_webmcp_commands()"));

    // 4. bot_attach_web_view.rs invariants:
    //    - LoadingChanged { is_loading: false } probes WebMCP readiness even at 0-FPS idle
    //    - load_fapp_offline does not prematurely mark webmcp_page_ready = true
    let wv_src =
        std::fs::read_to_string(root.join("components/bots/bot_attach_web_view.rs")).unwrap();
    assert!(wv_src.contains("pub fn probe_webmcp_ready(&mut self)"));
    assert!(wv_src.contains("self.probe_webmcp_ready();"));
    assert!(!wv_src.contains("self.webmcp_page_ready = true;\n        self.launch(entry, spec.entry_uri.clone());"));
}

#[test]
fn test_webmcp_d1_d2_d3_d4_root_cause_invariants() {
    let root = desktop_src_root();

    // D1: Prevent premature bridgeless WKWebView attachment, verify posture & auto-recreate,
    //     and proactively set CompatReadOnly on normal Mini App /launch flows.
    let wk_src = std::fs::read_to_string(root.join("components/bots/macos_wkwebview.rs")).unwrap();
    assert!(wk_src.contains("pub fn has_telegram_bridge(&self) -> bool"));
    assert!(wk_src.contains("pub fn has_fabushi_host_bridge(&self) -> bool"));
    assert!(wk_src.contains("pub fn is_hosted_url_isolated(&self) -> bool"));
    assert!(wk_src.contains("pub fn profile_id(&self) -> Option<&str>"));

    let wv_src =
        std::fs::read_to_string(root.join("components/bots/bot_attach_web_view.rs")).unwrap();
    assert!(wv_src.contains("if self.macos_webview.is_none() && self.should_attach_native_webview()"));
    assert!(wv_src.contains("pub fn ensure_native_webview_posture_matches(&mut self) -> bool"));
    assert!(wv_src.contains("self.ensure_native_webview_posture_matches();"));
    assert!(wv_src.contains("pub fn schedule_webmcp_ready_recovery(&mut self, cx: &mut Context<Self>)"));
    assert!(wv_src.contains("pub fn flush_pending_webmcp_queue_force(&mut self)"));
    assert!(wv_src.contains("\"webmcp_response_deserialize_error\""));
    assert!(wv_src.contains(
        "if !self.pending_actions.is_empty()\n                || (cx.is_none() && !self.deferred_fapp_rpcs.is_empty())\n            {\n                changed = true;\n            }"
    ));

    let catalog_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_miniapp_catalog.rs")).unwrap();
    assert!(catalog_src.contains("w.bridge_injection = fabushi_harness::apps::HostedWebBridgeMode::CompatReadOnly;"));
    assert!(catalog_src.contains("self.ensure_active_side_panel_chat_bound(cx);"));
    assert!(catalog_src.contains("find_miniapp_entity_for_target_filtered("));
    assert!(catalog_src.contains("w.has_native_webview_posture_mismatch()"));
    assert!(catalog_src.contains("let preserved = w.take_pending_webmcp_commands();"));

    // D2: Unmounted background-chat / inactive side-panel / hidden floating tabs mount a hidden
    //     1x1 sync canvas with visible=false so WKWebView attaches without focus steal or bleed.
    let overlays_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_overlays_render.rs")).unwrap();
    assert!(overlays_src.contains("fn push_hidden_webmcp_sync_layer("));
    assert!(overlays_src.contains("this.sync_native_webview(window, bounds, false, entity_cx)"));

    // D3: app_id + bot_user_id matching in shell_floating_tabs.rs.
    let float_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_floating_tabs.rs")).unwrap();
    assert!(float_src.contains("pub fn find_miniapp_entity_for_target_with_app_id("));

    // D4: Checked send_webmcp_result return value in shell_miniapps_bots.rs.
    let bots_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_miniapps_bots.rs")).unwrap();
    assert!(bots_src.contains("if !self.client.send_webmcp_result(resp)"));
}

#[test]
fn test_miniapp_dark_underpage_banner_cleanup_and_flagship_autoinstall_invariants() {
    let root = desktop_src_root();

    // 1. macOS 12+ WKWebView sets `underPageBackgroundColor` alongside `NSAppearance` in both
    //    `attach` and `set_color_scheme` to eliminate dark-mode white flashes.
    let wk_src = std::fs::read_to_string(root.join("components/bots/macos_wkwebview.rs")).unwrap();
    assert!(wk_src.contains("fn apply_webview_background_appearance("));
    assert!(wk_src.contains("setUnderPageBackgroundColor:"));
    assert!(wk_src.contains("Self::apply_webview_background_appearance(webview, config.is_dark_mode);"));
    assert!(wk_src.contains("Self::apply_webview_background_appearance(self.webview, is_dark);"));

    // 2. Reactive `webmcp_cancel_tx` clears stuck `[AI 正在操控]` banners and expired waiters
    //    on local WebMCP timeout/drop without polling or clobbering manual takeover.
    let state_src = std::fs::read_to_string(root.join("views/app_shell/shell_state.rs")).unwrap();
    assert!(state_src.contains("pub webmcp_cancel_tx:"));

    let browser_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_bot_browser.rs")).unwrap();
    assert!(browser_src.contains("guard.webmcp_cancel_tx = Some(webmcp_cancel_tx);"));
    assert!(browser_src.contains("while let Some(cancelled_req_id) = webmcp_cancel_rx.recv().await"));

    let bridge_src =
        std::fs::read_to_string(root.join("views/app_shell/local_miniapp_bridge.rs")).unwrap();
    assert!(bridge_src.contains("async fn dispatch_webmcp_with_timeout("));
    assert!(bridge_src.contains("guard.webmcp_cancel_tx.clone()"));

    // 3. `launch_miniapp_for_webmcp` auto-hydrates the bundled flagship `.fapp` on demand via
    //    `ensure_flagship_fapp_ready(cx)` (respecting user uninstall tombstones) and clears
    //    stuck `AiControlling` banners when failing pending commands.
    let catalog_src =
        std::fs::read_to_string(root.join("views/app_shell/shell_miniapp_catalog.rs")).unwrap();
    assert!(catalog_src.contains("if targets_flagship && self.ensure_flagship_fapp_ready(cx).is_ok()"));
    assert!(catalog_src.contains("if ps.mode == MiniAppControlMode::AiControlling"));
}

#[test]
fn test_human_chat_approval_reply_parser_handles_explicit_replies_and_ignores_prose() {
    use gpui_telegram_desktop::components::tool_permission_dock::ToolApprovalDecision;
    use gpui_telegram_desktop::views::app_shell::shell_bot_browser::parse_human_chat_approval_reply;

    for approve_text in [
        "批准",
        "批准。",
        "同意！",
        "允许",
        "允许一次",
        "确认执行",
        "approve",
        "Allow Once",
        "/approve",
        "/approve apr_123",
    ] {
        assert_eq!(
            parse_human_chat_approval_reply(approve_text),
            Some((ToolApprovalDecision::AllowOnce, None)),
            "expected AllowOnce for {approve_text:?}"
        );
    }

    assert_eq!(
        parse_human_chat_approval_reply("始终允许"),
        Some((ToolApprovalDecision::AllowAlways, None))
    );
    assert_eq!(
        parse_human_chat_approval_reply("/approve permanent apr_1"),
        Some((ToolApprovalDecision::AllowAlways, None))
    );

    assert_eq!(
        parse_human_chat_approval_reply("拒绝"),
        Some((ToolApprovalDecision::Deny, None))
    );
    assert_eq!(
        parse_human_chat_approval_reply("拒绝：改用非 root 方式排查"),
        Some((
            ToolApprovalDecision::Deny,
            Some("改用非 root 方式排查".to_string())
        ))
    );
    assert_eq!(
        parse_human_chat_approval_reply("/deny do not run tcpdump"),
        Some((
            ToolApprovalDecision::Deny,
            Some("do not run tcpdump".to_string())
        ))
    );

    // Normal conversational prose must never be hijacked as an approval decision.
    for prose in [
        "帮我抓一下 en0 的 UDP 包看看出口流向",
        "请先解释一下为什么要执行 sudo tcpdump",
        "为什么没有弹出授权卡片？",
        "Can you check why approval did not show up?",
    ] {
        assert_eq!(
            parse_human_chat_approval_reply(prose),
            None,
            "prose must not be misparsed as approval: {prose:?}"
        );
    }
}

#[test]
fn test_tool_permission_dock_forbids_saving_and_auto_accept_for_sudo_and_no_save() {
    use gpui_telegram_desktop::components::tool_permission_dock::{
        PendingToolApproval, ToolApprovalPolicyTier,
    };
    use gpui_telegram_desktop::views::openbot::tool_permission_dock::UpgradedToolPermissionRequest;

    let sudo_req = PendingToolApproval {
        id: "apr_sudo_1".to_string(),
        tool_name: "terminal".to_string(),
        summary: "Elevated privilege command".to_string(),
        arguments_preview: "sudo tcpdump -i en0 -c 5 udp".to_string(),
        risk_level: "caution:no_save".to_string(),
        created_at: "12:00".to_string(),
        target: "sudo tcpdump -i en0 -c 5 udp".to_string(),
        cwd: String::new(),
        policy_tier: ToolApprovalPolicyTier::Ask,
    };
    let upgraded = UpgradedToolPermissionRequest::from_pending_inferred(sudo_req, "sess-1");
    assert!(!upgraded.can_save, "sudo/no_save must forbid Always Allow");
    assert!(upgraded.required, "sudo/no_save must be non-bypassable");
    assert!(
        !upgraded.should_auto_accept(true),
        "Shift+Cmd+A auto-accept must never bypass sudo approval"
    );
}

#[test]
fn test_bot_profile_inspector_hydrates_policy_and_emits_real_backup_and_folder_actions() {
    use fabushi_harness::security::{BotAccessLevel, BotRuntimePolicy};
    use gpui_telegram_desktop::views::context_inspector::ContextInspector;
    use gpui_telegram_desktop::views::drawer::inspector_tabs::OpenBotInspectorAction;

    let mut insp = ContextInspector::new();
    let policy = BotRuntimePolicy {
        access_level: BotAccessLevel::Workspace,
        computer_use: false,
        allow_local_scripts: false,
        backup_models_auto: false,
        backup_models: vec!["claude-sonnet-4".to_string()],
        additional_folders: vec!["/tmp/shared-docs".to_string()],
        excluded_folders: vec!["/tmp/secrets".to_string()],
        busy_mode: "queue".to_string(),
        allow_autonomous_moments: false,
        persona_override: Some("Always verify locally.".to_string()),
        updated_at_ms: 12345,
        ..Default::default()
    };
    insp.apply_bot_runtime_policy(&policy);
    assert_eq!(insp.bot_access_level, "workspace");
    assert!(!insp.bot_computer_use);
    assert!(!insp.bot_allow_automation);
    assert!(!insp.bot_allow_autonomous_moments);
    assert!(!insp.bot_backup_models_auto);
    assert_eq!(insp.bot_backup_models, vec!["claude-sonnet-4"]);
    assert_eq!(insp.bot_additional_folders, vec!["/tmp/shared-docs"]);
    assert_eq!(insp.bot_excluded_folders, vec!["/tmp/secrets"]);
    assert_eq!(insp.bot_busy_mode, "queue");

    insp.bot_backup_model_draft = "gemini-2.5-pro".to_string();
    assert!(insp.add_bot_backup_model_from_draft());
    assert_eq!(
        insp.pending_openbot_action,
        Some(OpenBotInspectorAction::SetBotBackupModels {
            auto_failover: false,
            models: vec![
                "claude-sonnet-4".to_string(),
                "gemini-2.5-pro".to_string()
            ],
        })
    );

    insp.bot_folder_draft = "/tmp/no-access".to_string();
    insp.bot_folder_draft_excluded = true;
    assert!(insp.add_bot_folder_from_draft());
    assert_eq!(
        insp.pending_openbot_action,
        Some(OpenBotInspectorAction::SetBotFolders {
            additional_folders: vec!["/tmp/shared-docs".to_string()],
            excluded_folders: vec![
                "/tmp/secrets".to_string(),
                "/tmp/no-access".to_string()
            ],
        })
    );
}

#[test]
fn test_bot_profile_inspector_hydrates_and_emits_proactive_butler_policy() {
    use fabushi_harness::security::BotRuntimePolicy;
    use gpui_telegram_desktop::views::context_inspector::ContextInspector;
    use gpui_telegram_desktop::views::drawer::inspector_tabs::OpenBotInspectorAction;

    let mut insp = ContextInspector::new();
    let policy = BotRuntimePolicy {
        proactive_enabled: false,
        proactive_idle_only: false,
        quiet_hours_enabled: true,
        quiet_hours_start_hour: 22,
        quiet_hours_end_hour: 7,
        daily_proactive_token_cap: 60_000,
        daily_chat_nudge_cap: 6,
        daily_moment_cap: 5,
        dreaming_enabled: false,
        ..Default::default()
    };
    insp.apply_bot_runtime_policy(&policy);
    assert!(!insp.bot_proactive_enabled);
    assert!(!insp.bot_proactive_idle_only);
    assert!(insp.bot_quiet_hours_enabled);
    assert_eq!(insp.bot_quiet_hours_start_hour, 22);
    assert_eq!(insp.bot_quiet_hours_end_hour, 7);
    assert_eq!(insp.bot_daily_proactive_token_cap, 60_000);
    assert_eq!(insp.bot_daily_chat_nudge_cap, 6);
    assert_eq!(insp.bot_daily_moment_cap, 5);
    assert!(!insp.bot_dreaming_enabled);

    insp.bot_proactive_enabled = true;
    insp.bot_daily_moment_cap = 3;
    insp.emit_bot_proactive_policy_action();
    assert_eq!(
        insp.pending_openbot_action,
        Some(OpenBotInspectorAction::UpdateBotProactivePolicy {
            proactive_enabled: true,
            proactive_idle_only: false,
            quiet_hours_enabled: true,
            quiet_hours_start_hour: 22,
            quiet_hours_end_hour: 7,
            daily_proactive_token_cap: 60_000,
            daily_chat_nudge_cap: 6,
            daily_moment_cap: 3,
            dreaming_enabled: false,
        })
    );
}



