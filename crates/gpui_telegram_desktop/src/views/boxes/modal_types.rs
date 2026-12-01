use crate::views::boxes::edit_privacy_box::PrivacyRuleOption;
use crate::views::boxes::report_messages_box::ReportReason;
use crate::views::stage::cards::{PollOption, PollType};
use gpui_telegram_client::ProxyEndpointRecord;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallLogEntry {
    pub peer_name: String,
    pub description: String,
    pub timestamp: String,
    pub is_missed: bool,
    pub is_video: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorySlideEntry {
    pub story_id: String,
    pub user_id: u64,
    pub peer_name: String,
    pub media_id: Option<String>,
    pub local_media_path: Option<String>,
    pub media_type: String,
    pub caption: String,
    pub privacy: String,
    pub views_count: u32,
    pub is_viewed: bool,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub is_mine: bool,
    pub my_reaction: Option<String>,
    pub bg_color: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactModalRecord {
    pub user_id: u64,
    pub first_name: String,
    pub last_name: String,
    pub username: String,
    pub phone: String,
    pub chat_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModalDialogKind {
    CreatePoll,
    ForwardMessages {
        message_ids: Vec<u64>,
        preview_snippet: String,
    },
    NewGroup,
    NewChannel,
    Contacts,
    AddContact,
    CallsHistory,
    ConnectionProxy,
    TranslateMessage {
        original_text: String,
    },
    MediaEditor {
        initial_caption: String,
        is_video: bool,
    },
    DeleteMessages {
        message_ids: Vec<u64>,
        peer_name: String,
    },
    PinMessage {
        message_id: u64,
        peer_name: String,
        is_group: bool,
    },
    ReportMessage {
        message_ids: Vec<u64>,
        peer_name: String,
    },
    BackgroundPicker {
        peer_name: Option<String>,
    },
    PasscodeSetup,
    LanguagePicker,
    EditPeer {
        peer_title: String,
        peer_username: String,
        peer_bio: String,
        is_channel: bool,
    },
    EditPrivacy {
        category: String,
    },
    StarGifts {
        peer_name: String,
    },
    SendCredits {
        invoice_title: String,
        stars_amount: u64,
        balance_stars: u64,
    },
    ExportData {
        chat_title: String,
    },
    InstantView {
        title: String,
        url: String,
        body_paragraphs: Vec<String>,
    },
    StoriesViewer {
        peer_name: String,
    },
    CreateStory,
    ShortcutsLegend,
    AboutTelegram,
    InfoDocument {
        title: String,
        body: String,
    },
    ClearChatHistory {
        peer_name: String,
    },
    LeaveOrDeleteChat {
        peer_name: String,
        is_group: bool,
    },
    ScheduleMessage {
        text: String,
        editing_scheduled_id: Option<i64>,
    },
    SendLocation,
    ShareContact,
    CreateTodo,
    AppendTodoItem {
        msg_id: u64,
    },
    PollVoters {
        question: String,
        voters: Vec<(String, String)>,
    },
    ReactionVoters {
        message_id: u64,
        filter_emoji: Option<String>,
        entries: Vec<(String, String)>,
    },
    AddSavedTag {
        msg_id: u64,
    },
    CreateStickerSet,
    UploadGif,
    // M4 Part 2: Admin Suite, Forum Topics, Invites, Join Requests, Admin Log, Contacts CRUD & QR Card
    EditMemberRights {
        chat_id: u64,
        user_id: u64,
        member_name: String,
        current_role: String,
        current_admin_title: String,
        current_admin_rights: u32,
        current_banned_rights: u32,
        current_until_date_ms: Option<i64>,
        is_channel: bool,
        can_add_admins: bool,
    },
    EditChatPermissions {
        chat_id: u64,
        is_channel: bool,
        default_banned_rights: u32,
        slowmode_seconds: u32,
        no_forwards: bool,
        is_forum: bool,
    },
    ManageInviteLinks {
        chat_id: u64,
        invites: Vec<gpui_telegram_proto::contracts::InviteLinkDto>,
    },
    JoinByInviteLink,
    ManageJoinRequests {
        chat_id: u64,
        requests: Vec<gpui_telegram_client::net::m2_dtos::JoinRequestDto>,
    },
    AdminLogViewer {
        chat_id: u64,
        entries: Vec<gpui_telegram_client::net::m2_dtos::AdminLogEntryDto>,
        has_more: bool,
        active_filter: String,
        search_query: String,
    },
    LinkDiscussionGroup {
        channel_id: u64,
        current_linked_chat_id: Option<i64>,
        candidate_groups: Vec<(u64, String)>,
    },
    TransferOwnership {
        chat_id: u64,
        candidates: Vec<(u64, String)>,
    },
    ManageForumTopic {
        chat_id: u64,
        topic_id: Option<i64>,
        initial_title: String,
        icon_color: i32,
        is_pinned: bool,
        is_closed: bool,
    },
    EditContact {
        user_id: u64,
        first_name: String,
        last_name: String,
        username: String,
        phone: String,
    },
    QrCard {
        title: String,
        subtitle: String,
        link_url: String,
    },
    // M5 Part 2: First-Class Bot Interactive UX & BotFather Management Console
    ChooseChatForInline {
        bot_username: String,
        query: String,
    },
    BotLoginUrlConfirm {
        url: String,
        forward_text: Option<String>,
        bot_username: Option<String>,
        request_write_access: bool,
    },
    ChooseRequestedPeer {
        request_id: i32,
        peer_type: String,
        user_is_bot: Option<bool>,
        max_quantity: Option<u32>,
        candidates: Vec<(u64, String, bool)>,
    },
    BotDeveloperConsole {
        bot_id: u64,
        bot_username: String,
        bot_display_name: String,
    },
}

#[derive(Debug, Clone)]
pub enum ModalActionOutcome {
    CreatePollSubmitted {
        question: String,
        poll_type: PollType,
        options: Vec<PollOption>,
    },
    ForwardToChat {
        target_chat_id: u64,
        message_ids: Vec<u64>,
        show_sender: bool,
        extra_caption: String,
    },
    CreateGroupSubmitted {
        title: String,
        members_count: usize,
        enable_forum_topics: bool,
    },
    CreateChannelSubmitted {
        title: String,
        username_slug: String,
        is_public: bool,
    },
    OpenContactChat {
        name: String,
        initials: String,
        color: u32,
    },
    AddContactSubmitted {
        first_name: String,
        last_name: String,
        phone: String,
    },
    StartCallWithPeer {
        peer_name: String,
        is_video: bool,
    },
    SelectProxy {
        proxy_id: u32,
    },
    AddProxy(ProxyEndpointRecord),
    CopyToClipboard(String),
    SendEditedMedia {
        is_video: bool,
        aspect_label: String,
        rotation_deg: u32,
        has_spoiler: bool,
        uncompressed_file: bool,
        caption: String,
    },
    ConfirmDeleteMessages {
        message_ids: Vec<u64>,
        revoke_for_everyone: bool,
    },
    ConfirmPinMessage {
        message_id: u64,
        notify_members: bool,
        pin_for_both: bool,
    },
    SubmitReport {
        message_ids: Vec<u64>,
        reason: ReportReason,
        comment: String,
    },
    SelectBackground {
        preset_id: String,
    },
    SetLocalPasscode(Option<String>),
    SelectLanguage {
        language_code: String,
    },
    SavePeerEdit {
        title: String,
        username: String,
        bio: String,
    },
    SavePrivacyRule {
        category: String,
        rule: PrivacyRuleOption,
    },
    SendStarGift {
        emoji: String,
        title: String,
        stars: u64,
    },
    ConfirmSendCredits {
        invoice_title: String,
        stars_amount: u64,
    },
    RunChatExport {
        format_json: bool,
    },
    SendStoryReply {
        peer_name: String,
        text: String,
    },
    ConfirmClearChatHistory {
        also_for_peer: bool,
    },
    ConfirmLeaveOrDeleteChat,
    CheckForUpdates,
    CreatePollExtendedSubmitted {
        question: String,
        poll_type: PollType,
        options: Vec<PollOption>,
        allows_multiple_answers: bool,
        is_anonymous: bool,
        correct_option_id: Option<u8>,
        solution: Option<String>,
        close_period: Option<u32>,
        hide_results_until_close: bool,
        revoting_disabled: bool,
        shuffle_options: bool,
    },
    ForwardMessagesExtended {
        target_chat_id: u64,
        message_ids: Vec<u64>,
        show_sender: bool,
        drop_media_captions: bool,
        silent: bool,
        extra_caption: String,
    },
    RequestTranslateLanguage {
        original_text: String,
        target_lang_label: String,
        target_lang_code: String,
    },
    ScheduleMessageSubmitted {
        text: String,
        scheduled_at_ms: i64,
        send_when_online: bool,
        repeat_period_seconds: Option<u32>,
        silent: bool,
        editing_scheduled_id: Option<i64>,
    },
    SendLocationSubmitted {
        latitude: f64,
        longitude: f64,
        live_period_seconds: Option<u32>,
        venue_title: Option<String>,
        venue_address: Option<String>,
    },
    ShareContactSubmitted {
        phone_number: String,
        first_name: String,
        last_name: Option<String>,
        user_id: Option<i64>,
    },
    CreateTodoSubmitted {
        title: String,
        items: Vec<String>,
    },
    AppendTodoItemSubmitted {
        msg_id: u64,
        title: String,
        assignee: Option<String>,
    },
    AddSavedTagSubmitted {
        msg_id: u64,
        emoji: String,
        title: Option<String>,
    },
    CreateStickerSetSubmitted {
        short_name: String,
        title: String,
        emoji: String,
        file_id_or_path: String,
    },
    UploadGifSubmitted {
        title: String,
        tags: Vec<String>,
        file_id_or_path: String,
    },
    // M4 Part 2: Admin Suite, Forum Topics, Invites, Join Requests, Contacts CRUD & Peer Avatar outcomes
    SaveMemberAdminRights {
        chat_id: u64,
        user_id: u64,
        role: String,
        admin_rights: u32,
        admin_title: String,
        is_anonymous: bool,
    },
    SaveMemberRestriction {
        chat_id: u64,
        user_id: u64,
        banned_rights: u32,
        until_date_ms: Option<i64>,
    },
    KickChatMember {
        chat_id: u64,
        user_id: u64,
    },
    SaveChatPermissionsAndSettings {
        chat_id: u64,
        default_banned_rights: u32,
        slowmode_seconds: u32,
        no_forwards: bool,
        is_forum: Option<bool>,
    },
    CreateInviteLinkSubmitted {
        chat_id: u64,
        title: Option<String>,
        usage_limit: Option<u32>,
        expire_date_ms: Option<i64>,
        request_needed: bool,
    },
    RevokeInviteById {
        chat_id: u64,
        invite_id: String,
    },
    JoinInviteSubmitted {
        code_or_link: String,
    },
    DecideJoinRequest {
        chat_id: u64,
        user_id: u64,
        approve: bool,
    },
    ApproveAllJoinRequests {
        chat_id: u64,
        user_ids: Vec<u64>,
    },
    ReloadAdminLog {
        chat_id: u64,
        filter: String,
        query: String,
        before_id: Option<i64>,
    },
    SaveDiscussionLink {
        channel_id: u64,
        linked_chat_id: i64,
    },
    TransferOwnershipSubmitted {
        chat_id: u64,
        new_owner_user_id: u64,
        password: String,
    },
    SaveForumTopicSubmitted {
        chat_id: u64,
        topic_id: Option<i64>,
        title: String,
        icon_color: i32,
        is_pinned: bool,
        is_closed: bool,
    },
    DeleteForumTopicSubmitted {
        chat_id: u64,
        topic_id: i64,
    },
    EditContactSubmitted {
        user_id: u64,
        first_name: String,
        last_name: String,
        username: Option<String>,
        phone: String,
    },
    DeleteContact {
        user_id: u64,
    },
    PickPeerAvatar,
    // M5 Part 1: Stories E2E & Extended Privacy Exceptions
    PickStoryMedia,
    OpenCreateStoryModal,
    CreateStorySubmitted {
        media_path: Option<String>,
        media_type: String,
        caption: String,
        privacy: String,
        ttl_hours: u32,
        allow_user_ids: Vec<u64>,
    },
    ViewStory {
        story_id: String,
    },
    ReactStory {
        story_id: String,
        emoji: String,
    },
    DeleteStory {
        story_id: String,
    },
    SavePrivacyRuleExtended {
        category: String,
        rule: PrivacyRuleOption,
        allow_user_ids: Vec<u64>,
        deny_user_ids: Vec<u64>,
    },
    // M5 Part 2: Inline Switch, LoginUrl Confirm, RequestPeer & BotFather Developer Console
    ChooseChatForInlineSelected {
        target_chat_id: u64,
        bot_username: String,
        query: String,
    },
    ConfirmBotLoginUrl {
        url: String,
        bot_username: Option<String>,
        request_write_access: bool,
    },
    ChooseRequestedPeerSelected {
        request_id: i32,
        peer_type: String,
        peer_id: u64,
        peer_name: String,
    },
    BotDevRotateToken {
        bot_id: u64,
    },
    BotDevUpdatePrivacyMode {
        bot_id: u64,
        can_read_all_group_messages: bool,
    },
    BotDevLoadLocalizedInfo {
        bot_id: u64,
        language_code: String,
    },
    BotDevSaveLocalizedInfo {
        bot_id: u64,
        language_code: String,
        name: Option<String>,
        description: Option<String>,
        short_description: Option<String>,
    },
    BotDevRefreshMediaPreviews {
        bot_id: u64,
        language_code: Option<String>,
    },
    BotDevAddMediaPreview {
        bot_id: u64,
        language_code: Option<String>,
        media_type: String,
        file_id: String,
        caption: Option<String>,
    },
    BotDevDeleteMediaPreview {
        bot_id: u64,
        preview_id: String,
    },
    BotDevTransferOwnership {
        bot_id: u64,
        new_owner_user_id: u64,
        password: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTextField {
    Primary,
    Secondary,
    Tertiary,
    OptionIndex(usize),
}
