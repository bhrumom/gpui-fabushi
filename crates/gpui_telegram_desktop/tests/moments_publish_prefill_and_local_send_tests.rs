//! Regression tests for Moments "总结发动态" composer prefill UX and local Fabushi Bot routing
//! parity in `AppShell::send_rich_text_options`.

#[test]
fn test_ask_bot_publish_moment_executes_living_reflection_directly_in_moments() {
    let src = include_str!("../src/views/app_shell/shell_community.rs");
    let start = src
        .find("CommunityWorkspaceAction::AskBotPublishMoment")
        .expect("AskBotPublishMoment handler must exist in shell_community.rs");
    let end = src[start..]
        .find("CommunityWorkspaceAction::PlayMomentsMusic")
        .map(|offset| start + offset)
        .expect("PlayMomentsMusic must follow AskBotPublishMoment");
    let handler = &src[start..end];

    assert!(
        !handler.contains("send_rich_text_options(")
            && !handler.contains("append_outgoing_text(")
            && !handler.contains("leave_community_panel_if_active("),
        "AskBotPublishMoment must stay in Moments and never kick the user back to chat or send chat spam"
    );
    assert!(
        handler.contains("self.run_living_moments_organize_pass(Some((bot_user_id, bot_name)), cx)"),
        "AskBotPublishMoment must execute immediate living Moments reflection for the selected bot"
    );
    assert!(
        src.contains("proactive_service.run_due_commitments()")
            && src.contains("proactive_service")
            && src.contains("run_dreaming_now(")
            && src.contains("feed_service_bg.generate_now("),
        "run_living_moments_organize_pass must run real proactive commitments, dreaming consolidation, and feed generation"
    );
}

#[test]
fn test_send_rich_text_options_respects_local_fabushi_bot_mode() {
    let src = include_str!("../src/views/app_shell/shell_composer_actions.rs");
    let start = src
        .find("pub fn send_rich_text_options(")
        .expect("send_rich_text_options must exist in shell_composer_actions.rs");
    let end = src[start..]
        .find("pub fn upload_and_send_paths(")
        .map(|offset| start + offset)
        .expect("upload_and_send_paths must follow send_rich_text_options");
    let body = &src[start..end];

    assert!(
        body.contains("self.can_run_local_fabushi_turn(cx)")
            && body.contains("self.resolve_fabushi_bot_target(chat_id, cx)"),
        "send_rich_text_options must resolve local Fabushi Bot targets just like append_outgoing_text"
    );
    assert!(
        body.contains("let skip_server_bot_reply =")
            && body.contains("|| local_bot_target.is_some()")
            && body.contains("|| run_local_group;"),
        "send_rich_text_options must set skip_server_bot_reply when a local Fabushi Bot target is active"
    );
    assert!(
        body.contains("s.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread("),
        "send_rich_text_options must dispatch the local Fabushi Bot turn instead of falling through to server reply"
    );
}
