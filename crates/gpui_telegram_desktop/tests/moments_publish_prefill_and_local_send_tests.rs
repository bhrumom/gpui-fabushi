//! Regression tests for Moments "总结发动态" composer prefill UX and local Fabushi Bot routing
//! parity in `AppShell::send_rich_text_options`.

#[test]
fn test_ask_bot_publish_moment_prefills_composer_instead_of_auto_sending() {
    let src = include_str!("../src/views/app_shell/shell_community.rs");
    let start = src
        .find("CommunityWorkspaceAction::AskBotPublishMoment")
        .expect("AskBotPublishMoment handler must exist in shell_community.rs");
    let end = src[start..]
        .find("pub fn handle_feed_internal_deep_link")
        .map(|offset| start + offset)
        .expect("handle_feed_internal_deep_link must follow AskBotPublishMoment");
    let handler = &src[start..end];

    assert!(
        !handler.contains("send_rich_text_options("),
        "AskBotPublishMoment must NOT auto-send via send_rich_text_options; it must let the user review and click Send"
    );
    assert!(
        !handler.contains("append_outgoing_text(")
            && !handler.contains("append_non_composer_outgoing_text("),
        "AskBotPublishMoment must NOT auto-dispatch outgoing chat messages"
    );
    assert!(
        handler.contains("c.set_text(prompt)"),
        "AskBotPublishMoment must prefill the preset summary prompt into self.composer"
    );
    assert!(
        handler.contains("self.set_composer_focused(true, cx)"),
        "AskBotPublishMoment must focus the chat composer so the user can edit or send immediately"
    );
    assert!(
        handler.contains("bump_draft_op_gen_and_clear_in_flight(cid)"),
        "AskBotPublishMoment must bump draft op gen so async draft hydration cannot clobber the prefilled prompt"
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
        body.contains("let skip_server_bot_reply = local_bot_target.is_some() || run_local_group;"),
        "send_rich_text_options must set skip_server_bot_reply when a local Fabushi Bot target is active"
    );
    assert!(
        body.contains("s.spawn_local_fabushi_turn_in_thread("),
        "send_rich_text_options must dispatch the local Fabushi Bot turn instead of falling through to server reply"
    );
}
