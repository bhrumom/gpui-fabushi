use crate::views::app_shell::modal_container::macos_modal_backdrop_rgba;
use crate::views::boxes::modal_render_gifts_stories::{
    render_create_story, render_send_credits, render_star_gifts, render_stories_viewer,
};
use crate::views::boxes::modal_render_media_bg::{
    render_background_picker, render_media_editor, render_translate_box,
};
use crate::views::boxes::modal_render_misc::{
    render_about_telegram, render_export_data, render_info_document, render_instant_view,
    render_language_picker, render_shortcuts_legend,
};
use crate::views::boxes::modal_render_moderation::{
    render_clear_chat_history, render_delete_messages, render_leave_or_delete_chat,
    render_pin_message, render_report_message,
};
use crate::views::boxes::modal_render_peers::{
    render_edit_peer, render_new_channel, render_new_group,
};
use crate::views::boxes::modal_render_poll_fwd::{
    render_add_saved_tag, render_append_todo_item, render_create_poll, render_create_sticker_set,
    render_create_todo, render_forward_box, render_poll_voters, render_reaction_voters,
    render_schedule_message, render_send_location, render_share_contact, render_upload_gif,
};
use crate::views::boxes::modal_render_admin::{
    render_admin_log_viewer, render_edit_chat_permissions, render_edit_member_rights,
    render_join_by_invite_link, render_link_discussion_group, render_manage_forum_topic,
    render_manage_invite_links, render_manage_join_requests, render_transfer_ownership,
};
use crate::views::boxes::modal_render_bot_dev::{
    render_bot_developer_console, render_bot_login_url_confirm, render_choose_chat_for_inline,
    render_choose_requested_peer,
};
use crate::views::boxes::modal_render_security::{
    render_connection_proxy, render_edit_privacy, render_passcode_setup,
};
use crate::views::boxes::modal_theme::{DialogClose, DialogMut};
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::modal_boxes_suite::ActiveModalDialog;
use gpui::*;

pub fn render_dialog_overlay<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let Some(kind) = dlg.kind.clone() else {
        return div().into_any_element();
    };

    let content = match kind {
        ModalDialogKind::CreatePoll => render_create_poll(dlg, access, on_close, cx),
        ModalDialogKind::ForwardMessages {
            message_ids,
            preview_snippet,
        } => render_forward_box(dlg, message_ids, preview_snippet, access, on_close, cx),
        ModalDialogKind::NewGroup => render_new_group(dlg, access, on_close, cx),
        ModalDialogKind::NewChannel => render_new_channel(dlg, access, on_close, cx),
        ModalDialogKind::EditPeer {
            peer_title: _,
            peer_username: _,
            peer_bio: _,
            is_channel,
        } => render_edit_peer(dlg, is_channel, access, on_close, cx),
        ModalDialogKind::Contacts => {
            crate::views::boxes::modal_render_social::render_contacts_box(dlg, access, on_close, cx)
        }
        ModalDialogKind::AddContact => {
            crate::views::boxes::modal_render_social::render_add_contact(dlg, access, on_close, cx)
        }
        ModalDialogKind::CallsHistory => {
            crate::views::boxes::modal_render_social::render_calls_history(
                dlg, access, on_close, cx,
            )
        }
        ModalDialogKind::ConnectionProxy => render_connection_proxy(dlg, access, on_close, cx),
        ModalDialogKind::TranslateMessage { original_text } => {
            render_translate_box(dlg, original_text, access, on_close, cx)
        }
        ModalDialogKind::MediaEditor { is_video, .. } => {
            render_media_editor(dlg, is_video, access, on_close, cx)
        }
        ModalDialogKind::DeleteMessages {
            message_ids,
            peer_name,
        } => render_delete_messages(dlg, message_ids, peer_name, access, on_close, cx),
        ModalDialogKind::PinMessage {
            message_id,
            peer_name,
            is_group,
        } => render_pin_message(dlg, message_id, peer_name, is_group, access, on_close, cx),
        ModalDialogKind::ReportMessage {
            message_ids,
            peer_name,
        } => render_report_message(dlg, message_ids, peer_name, access, on_close, cx),
        ModalDialogKind::BackgroundPicker { peer_name } => {
            render_background_picker(dlg, peer_name, access, on_close, cx)
        }
        ModalDialogKind::PasscodeSetup => render_passcode_setup(dlg, access, on_close, cx),
        ModalDialogKind::LanguagePicker => render_language_picker(dlg, access, on_close, cx),
        ModalDialogKind::EditPrivacy { category } => {
            render_edit_privacy(dlg, category, access, on_close, cx)
        }
        ModalDialogKind::StarGifts { peer_name } => {
            render_star_gifts(dlg, peer_name, access, on_close, cx)
        }
        ModalDialogKind::SendCredits {
            invoice_title,
            stars_amount,
            balance_stars,
        } => render_send_credits(
            dlg,
            invoice_title,
            stars_amount,
            balance_stars,
            access,
            on_close,
            cx,
        ),
        ModalDialogKind::ExportData { chat_title } => {
            render_export_data(dlg, chat_title, access, on_close, cx)
        }
        ModalDialogKind::InstantView {
            title,
            url,
            body_paragraphs,
        } => render_instant_view(dlg, title, url, body_paragraphs, access, on_close, cx),
        ModalDialogKind::StoriesViewer { peer_name } => {
            render_stories_viewer(dlg, peer_name, access, on_close, cx)
        }
        ModalDialogKind::CreateStory => render_create_story(dlg, access, on_close, cx),
        ModalDialogKind::ShortcutsLegend => render_shortcuts_legend(dlg, on_close, cx),
        ModalDialogKind::AboutTelegram => render_about_telegram(dlg, access, on_close, cx),
        ModalDialogKind::InfoDocument { title, body } => {
            render_info_document(dlg, title, body, on_close, cx)
        }
        ModalDialogKind::ClearChatHistory { peer_name } => {
            render_clear_chat_history(dlg, peer_name, access, on_close, cx)
        }
        ModalDialogKind::LeaveOrDeleteChat { peer_name, is_group } => {
            render_leave_or_delete_chat(dlg, peer_name, is_group, access, on_close, cx)
        }
        ModalDialogKind::ScheduleMessage { editing_scheduled_id, .. } => {
            render_schedule_message(dlg, editing_scheduled_id, access, on_close, cx)
        }
        ModalDialogKind::SendLocation => render_send_location(dlg, access, on_close, cx),
        ModalDialogKind::ShareContact => render_share_contact(dlg, access, on_close, cx),
        ModalDialogKind::CreateTodo => render_create_todo(dlg, access, on_close, cx),
        ModalDialogKind::AppendTodoItem { msg_id } => {
            render_append_todo_item(dlg, msg_id, access, on_close, cx)
        }
        ModalDialogKind::PollVoters { question, voters } => {
            render_poll_voters(dlg, question, voters, on_close, cx)
        }
        ModalDialogKind::ReactionVoters { filter_emoji, entries, .. } => {
            render_reaction_voters(dlg, filter_emoji, entries, on_close, cx)
        }
        ModalDialogKind::AddSavedTag { msg_id } => {
            render_add_saved_tag(dlg, msg_id, access, on_close, cx)
        }
        ModalDialogKind::CreateStickerSet => {
            render_create_sticker_set(dlg, access, on_close, cx)
        }
        ModalDialogKind::UploadGif => render_upload_gif(dlg, access, on_close, cx),
        ModalDialogKind::EditMemberRights {
            chat_id,
            user_id,
            member_name,
            current_role,
            is_channel,
            can_add_admins,
            ..
        } => render_edit_member_rights(
            dlg,
            chat_id,
            user_id,
            member_name,
            current_role,
            is_channel,
            can_add_admins,
            access,
            on_close,
            cx,
        ),
        ModalDialogKind::EditChatPermissions {
            chat_id,
            is_channel,
            ..
        } => render_edit_chat_permissions(dlg, chat_id, is_channel, access, on_close, cx),
        ModalDialogKind::ManageInviteLinks { chat_id, invites } => {
            render_manage_invite_links(dlg, chat_id, invites, access, on_close, cx)
        }
        ModalDialogKind::JoinByInviteLink => {
            render_join_by_invite_link(dlg, access, on_close, cx)
        }
        ModalDialogKind::ManageJoinRequests { chat_id, requests } => {
            render_manage_join_requests(dlg, chat_id, requests, access, on_close, cx)
        }
        ModalDialogKind::AdminLogViewer {
            chat_id,
            entries,
            has_more,
            active_filter,
            ..
        } => render_admin_log_viewer(
            dlg,
            chat_id,
            entries,
            has_more,
            active_filter,
            access,
            on_close,
            cx,
        ),
        ModalDialogKind::LinkDiscussionGroup {
            channel_id,
            current_linked_chat_id,
            candidate_groups,
        } => render_link_discussion_group(
            dlg,
            channel_id,
            current_linked_chat_id,
            candidate_groups,
            access,
            on_close,
            cx,
        ),
        ModalDialogKind::TransferOwnership {
            chat_id,
            candidates,
        } => render_transfer_ownership(dlg, chat_id, candidates, access, on_close, cx),
        ModalDialogKind::ManageForumTopic {
            chat_id,
            topic_id,
            ..
        } => render_manage_forum_topic(dlg, chat_id, topic_id, access, on_close, cx),
        ModalDialogKind::EditContact {
            user_id, username, ..
        } => crate::views::boxes::modal_render_social::render_edit_contact(
            dlg, user_id, username, access, on_close, cx,
        ),
        ModalDialogKind::QrCard {
            title,
            subtitle,
            link_url,
        } => crate::views::boxes::modal_render_social::render_qr_card(
            dlg, title, subtitle, link_url, access, on_close, cx,
        ),
        ModalDialogKind::ChooseChatForInline {
            bot_username,
            query,
        } => render_choose_chat_for_inline(dlg, bot_username, query, access, on_close, cx),
        ModalDialogKind::BotLoginUrlConfirm {
            url,
            forward_text,
            bot_username,
            request_write_access,
        } => render_bot_login_url_confirm(
            dlg,
            url,
            forward_text,
            bot_username,
            request_write_access,
            access,
            on_close,
            cx,
        ),
        ModalDialogKind::ChooseRequestedPeer {
            request_id,
            peer_type,
            user_is_bot,
            max_quantity,
            candidates,
        } => render_choose_requested_peer(
            dlg,
            request_id,
            peer_type,
            user_is_bot,
            max_quantity,
            candidates,
            access,
            on_close,
            cx,
        ),
        ModalDialogKind::BotDeveloperConsole {
            bot_id,
            bot_username,
            bot_display_name,
        } => render_bot_developer_console(
            dlg,
            bot_id,
            bot_username,
            bot_display_name,
            access,
            on_close,
            cx,
        ),
    };

    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(macos_modal_backdrop_rgba(dlg.palette))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _e, _w, cx| {
                on_close(this);
                cx.notify();
            }),
        )
        .child(content)
        .into_any_element()
}
