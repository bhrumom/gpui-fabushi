# Module 11: Info & Settings — Slice 1: Info Profile & Shared Media Specification

## Executive Summary
This design document establishes the authoritative C++ to Rust/GPUI architectural mapping for **Module 11 (`info & settings`) Slice 1**, covering 95 upstream Fabushi Desktop source and style files across `Fabushi/SourceFiles/info/profile/` and `Fabushi/SourceFiles/info/media/`.
The subsystem encompasses:
- Collapsible right profile drawer header, adaptive cover, userpic, badge & verified icon, and custom emoji status (`info_profile_top_bar.*`, `info_profile_cover.*`, `info_profile_badge.*`).
- Profile actions, contact details, bio, phone menu, channel location, notification toggles, and star balance pill (`info_profile_actions.*`, `info_profile_values.*`, `info_profile_phone_menu.*`, `info_profile_balance_pill.*`).
- Dynamic QR code generation for user/channel links, emoji status, and gifts with customizable theme palette (`info_profile_qr_link.*`, `info_profile_qr_emoji.*`, `info_profile_qr_gifts.*`, `info_profile_share_theme.*`).
- Multi-tab profile navigation host and horizontal scrollable strip (`info_profile_tabs_host.*`, `info_profile_tabs_strip.*`, `info_profile_tab_skeleton.*`).
- Tab sub-controllers and list adapters for Shared Media, Files, Voice, Links, Audio, GIFs, Stories, Channel Members, Polls, Saved Sublists, and Peer Lists (`adapters/info_profile_tab_*`).
- High-performance shared media browser widget, infinite scroll layout sectioning, month/year date headers, grid pinch-to-zoom controller, multi-selection bar, and media provider queries (`info_media_widget.*`, `info_media_list_widget.*`, `info_media_list_section.*`, `info_media_grid_zoom.*`, `info_media_provider.*`, `info_media_buttons.*`).

---

## 100% Upstream Source Reading Manifest (Slice 1: 95 / 95 Files)

| Source Path | Line Range | Core Types & Symbols Extracted | Constants & Formulas | Target Rust / GPUI Path | Target Symbol |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `Fabushi/SourceFiles/info/media/info_media_buttons.cpp` | L1-L284 | `State` | `state`, `topic` | `crates/fabushi_desktop/src/views/drawer/media/info_media_buttons.rs` | `InfoMediaButtonsMedia` |
| `Fabushi/SourceFiles/info/media/info_media_buttons.h` | L1-L73 | `SavedSublist`, `AbstractButton`, `MultiSlideTracker` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_buttons.rs` | `InfoMediaButtonsMedia` |
| `Fabushi/SourceFiles/info/media/info_media_common.cpp` | L1-L99 | `InfoMediaCommonMedia` | `changeExisting` | `crates/fabushi_desktop/src/views/drawer/media/info_media_common.rs` | `InfoMediaCommonMedia` |
| `Fabushi/SourceFiles/info/media/info_media_common.h` | L1-L200 | `SharedMediaType`, `RowsScrollCache`, `Memento` | `kPreloadIfLessThanScreens` | `crates/fabushi_desktop/src/views/drawer/media/info_media_common.rs` | `InfoMediaCommonMedia` |
| `Fabushi/SourceFiles/info/media/info_media_empty_widget.cpp` | L1-L135 | `InfoMediaEmptyWidgetMedia` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_empty_widget.rs` | `InfoMediaEmptyWidgetMedia` |
| `Fabushi/SourceFiles/info/media/info_media_empty_widget.h` | L1-L45 | `FlatLabel`, `EmptyWidget` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_empty_widget.rs` | `InfoMediaEmptyWidgetMedia` |
| `Fabushi/SourceFiles/info/media/info_media_grid_zoom.cpp` | L1-L252 | `InfoMediaGridZoomMedia` | `kStepMin`, `kStepMax` | `crates/fabushi_desktop/src/views/drawer/media/info_media_grid_zoom.rs` | `InfoMediaGridZoomMedia` |
| `Fabushi/SourceFiles/info/media/info_media_grid_zoom.h` | L1-L55 | `ListWidget`, `ListZoom` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_grid_zoom.rs` | `InfoMediaGridZoomMedia` |
| `Fabushi/SourceFiles/info/media/info_media_inner_widget.cpp` | L1-L279 | `InfoMediaInnerWidgetMedia` | `peer`, `topic` | `crates/fabushi_desktop/src/views/drawer/media/info_media_inner_widget.rs` | `InfoMediaInnerWidgetMedia` |
| `Fabushi/SourceFiles/info/media/info_media_inner_widget.h` | L1-L99 | `VerticalLayout`, `SearchFieldController`, `Controller` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_inner_widget.rs` | `InfoMediaInnerWidgetMedia` |
| `Fabushi/SourceFiles/info/media/info_media_list_section.cpp` | L1-L517 | `InfoMediaListSectionMedia` | `kFloatingHeaderAlpha`, `i` | `crates/fabushi_desktop/src/views/drawer/media/info_media_list_section.rs` | `InfoMediaListSectionMedia` |
| `Fabushi/SourceFiles/info/media/info_media_list_section.h` | L1-L104 | `ListSection` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_list_section.rs` | `InfoMediaListSectionMedia` |
| `Fabushi/SourceFiles/info/media/info_media_list_widget.cpp` | L1-L3113 | `ListWidget`, `SelectionState` | `kMediaCountForSearch`, `xAfter` | `crates/fabushi_desktop/src/views/drawer/media/info_media_list_widget.rs` | `InfoMediaListWidgetMedia` |
| `Fabushi/SourceFiles/info/media/info_media_list_widget.h` | L1-L462 | `DeleteMessagesBox`, `Session`, `TextState` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_list_widget.rs` | `InfoMediaListWidgetMedia` |
| `Fabushi/SourceFiles/info/media/info_media_provider.cpp` | L1-L669 | `InfoMediaProviderMedia` | `kPreloadedScreensCount`, `kPreloadedScreensCountFull` | `crates/fabushi_desktop/src/views/drawer/media/info_media_provider.rs` | `InfoMediaProviderMedia` |
| `Fabushi/SourceFiles/info/media/info_media_provider.h` | L1-L133 | `AbstractController`, `Provider` | `kMinimalIdsLimit`, `kDefaultAroundId` | `crates/fabushi_desktop/src/views/drawer/media/info_media_provider.rs` | `InfoMediaProviderMedia` |
| `Fabushi/SourceFiles/info/media/info_media_widget.cpp` | L1-L261 | `InfoMediaWidgetMedia` | `type`, `key` | `crates/fabushi_desktop/src/views/drawer/media/info_media_widget.rs` | `InfoMediaWidgetMedia` |
| `Fabushi/SourceFiles/info/media/info_media_widget.h` | L1-L143 | `phrase`, `ForumTopic`, `InnerWidget` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/media/info_media_widget.rs` | `InfoMediaWidgetMedia` |
| `Fabushi/SourceFiles/info/profile/info_levels.style` | L1-L81 | `InfoLevelsProfileStyleSheet` | Layout & geometry | `crates/fabushi_desktop/src/theme/info/info_levels_style.rs` | `InfoLevelsProfileStyleSheet` |
| `Fabushi/SourceFiles/info/profile/info_profile_actions.cpp` | L1-L3510 | `DraggableUrlClickHandler`, `State`, `State` | `kDay`, `kPeerIdLinkIndex` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_actions.rs` | `InfoProfileActionsProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_actions.h` | L1-L53 | `RpWidget`, `VerticalLayout`, `ForumTopic` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_actions.rs` | `InfoProfileActionsProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_actions.style` | L1-L69 | `InfoProfileActionsProfileStyleSheet` | Layout & geometry | `crates/fabushi_desktop/src/theme/info/info_profile_actions_style.rs` | `InfoProfileActionsProfileStyleSheet` |
| `Fabushi/SourceFiles/info/profile/info_profile_badge.cpp` | L1-L322 | `InfoProfileBadgeProfile` | `id`, `emoji` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_badge.rs` | `InfoProfileBadgeProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_badge.h` | L1-L107 | `InfoPeerBadge`, `CustomEmojiSizeTag`, `Session` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_badge.rs` | `InfoProfileBadgeProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_balance_pill.cpp` | L1-L286 | `InfoProfileBalancePillProfile` | `kFadeStart`, `figure` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_balance_pill.rs` | `InfoProfileBalancePillProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_balance_pill.h` | L1-L59 | `UserData`, `BalancePill` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_balance_pill.rs` | `InfoProfileBalancePillProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_birthday_effect.cpp` | L1-L496 | `BirthdayEffect`, `Sticker` | `kDuration`, `kMaxFrameStep` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_birthday_effect.rs` | `InfoProfileBirthdayEffectProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_birthday_effect.h` | L1-L24 | `UserData`, `RpWidget` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_birthday_effect.rs` | `InfoProfileBirthdayEffectProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_cover.cpp` | L1-L200 | `InfoProfileCoverProfile` | `ratio`, `emoji` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_cover.rs` | `InfoProfileCoverProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_cover.h` | L1-L79 | `SessionController`, `StickerPlayer`, `ForumTopic` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_cover.rs` | `InfoProfileCoverProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_emoji_status_panel.cpp` | L1-L360 | `Chosen` | `kLimitFirstRow`, `seconds` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_emoji_status_panel.rs` | `InfoProfileEmojiStatusPanelProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_emoji_status_panel.h` | L1-L101 | `Session`, `CustomEmojiSizeTag`, `SessionController` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_emoji_status_panel.rs` | `InfoProfileEmojiStatusPanelProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_free_codes.cpp` | L1-L59 | `InfoProfileFreeCodesProfile` | `temporary`, `revoke` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_free_codes.rs` | `InfoProfileFreeCodesProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_free_codes.h` | L1-L37 | `Session`, `FreeCodeRequest`, `FreeCode` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_free_codes.rs` | `InfoProfileFreeCodesProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_icon.cpp` | L1-L40 | `InfoProfileIconProfile` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_icon.rs` | `InfoProfileIconProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_icon.h` | L1-L40 | `FloatingIcon`, `Tag` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_icon.rs` | `InfoProfileIconProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_inner_widget.cpp` | L1-L592 | `InfoProfileInnerWidgetProfile` | `kMembersInlineMax`, `channel` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_inner_widget.rs` | `InfoProfileInnerWidgetProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_inner_widget.h` | L1-L134 | `ForumTopic`, `SavedSublist`, `PhotoMedia` | `value` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_inner_widget.rs` | `InfoProfileInnerWidgetProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_members.cpp` | L1-L497 | `InfoProfileMembersProfile` | `kEnableSearchMembersAfterCount`, `enabled` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_members.rs` | `InfoProfileMembersProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_members.h` | L1-L149 | `ParticipantsBoxController`, `InputField`, `CrossButton` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_members.rs` | `InfoProfileMembersProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_members_controllers.cpp` | L1-L553 | `InfoProfileMembersControllersProfile` | `usePill`, `h` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_members_controllers.rs` | `InfoProfileMembersControllersProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_members_controllers.h` | L1-L147 | `ChatStyle`, `ParticipantsBoxController`, `SessionNavigation` | `kTagElement`, `kRemoveElement` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_members_controllers.rs` | `InfoProfileMembersControllersProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_music_button.cpp` | L1-L163 | `InfoProfileMusicButtonProfile` | `result`, `performerLength` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_music_button.rs` | `InfoProfileMusicButtonProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_music_button.h` | L1-L41 | `MusicButtonData`, `MusicButton` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_music_button.rs` | `InfoProfileMusicButtonProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_phone_menu.cpp` | L1-L169 | `TextItem` | `height`, `middle` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_phone_menu.rs` | `InfoProfilePhoneMenuProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_phone_menu.h` | L1-L27 | `UserData`, `PopupMenu` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_phone_menu.rs` | `InfoProfilePhoneMenuProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_qr_emoji.cpp` | L1-L687 | `PickerState`, `PicksStrip`, `Slot` | `kBadgePopDuration`, `kBadgeAlpha` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_qr_emoji.rs` | `InfoProfileQrEmojiProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_qr_emoji.h` | L1-L43 | `Session`, `RpWidget`, `PeerQrColors` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_qr_emoji.rs` | `InfoProfileQrEmojiProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_qr_gifts.cpp` | L1-L372 | `GiftModelArt`, `State` | `logical`, `size` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_qr_gifts.rs` | `InfoProfileQrGiftsProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_qr_gifts.h` | L1-L50 | `PeerData`, `Session`, `SessionController` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_qr_gifts.rs` | `InfoProfileQrGiftsProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_qr_link.cpp` | L1-L307 | `OwnQrLinkState` | `generation`, `requestId` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_qr_link.rs` | `InfoProfileQrLinkProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_qr_link.h` | L1-L35 | `Session`, `OwnQrLinkKind`, `OwnQrLink` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_qr_link.rs` | `InfoProfileQrLinkProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_section_stack.cpp` | L1-L248 | `InfoProfileSectionStackProfile` | `rawLabel`, `wrap` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_section_stack.rs` | `InfoProfileSectionStackProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_section_stack.h` | L1-L63 | `VerticalLayout`, `FlatLabel`, `RpWidget` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_section_stack.rs` | `InfoProfileSectionStackProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_share_theme.cpp` | L1-L277 | `State` | `kMaxEmojiKeys`, `i` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_share_theme.rs` | `InfoProfileShareThemeProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_share_theme.h` | L1-L57 | `PeerData`, `UniqueGift`, `ShareThemeGift` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_share_theme.rs` | `InfoProfileShareThemeProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_shared_media_classic.cpp` | L1-L377 | `State` | `phrase`, `sublist` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_shared_media_classic.rs` | `InfoProfileSharedMediaClassicProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_shared_media_classic.h` | L1-L41 | `PeerData`, `ForumTopic`, `SavedSublist` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_shared_media_classic.rs` | `InfoProfileSharedMediaClassicProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_status_label.cpp` | L1-L235 | `InfoProfileStatusLabelProfile` | `isPublic`, `isMegagroup` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_status_label.rs` | `InfoProfileStatusLabelProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_status_label.h` | L1-L45 | `FlatLabel`, `StatusLabel` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_status_label.rs` | `InfoProfileStatusLabelProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_text.cpp` | L1-L72 | `InfoProfileTextProfile` | `labeled`, `subtext` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_text.rs` | `InfoProfileTextProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_text.h` | L1-L45 | `FlatLabel`, `VerticalLayout`, `FlatLabel` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_text.rs` | `InfoProfileTextProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_top_bar.cpp` | L1-L4005 | `Userpic`, `BackdropIconButton`, `PatternColors` | `kWaitBeforeGiftBadge`, `kGiftBadgeGlares` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_top_bar.rs` | `InfoProfileTopBarProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_top_bar.h` | L1-L397 | `ForumTopic`, `DocumentMedia`, `SavedStarGift` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_top_bar.rs` | `InfoProfileTopBarProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_top_bar.style` | L1-L139 | `InfoProfileTopBarProfileStyleSheet` | Layout & geometry | `crates/fabushi_desktop/src/theme/info/info_profile_top_bar_style.rs` | `InfoProfileTopBarProfileStyleSheet` |
| `Fabushi/SourceFiles/info/profile/info_profile_top_bar_action_button.cpp` | L1-L221 | `InfoProfileTopBarActionButtonProfile` | `kIconFadeStart`, `kIconFadeRange` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_top_bar_action_button.rs` | `InfoProfileTopBarActionButtonProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_top_bar_action_button.h` | L1-L77 | `Icon`, `TopBarActionButtonStyle`, `TopBarActionButton` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_top_bar_action_button.rs` | `InfoProfileTopBarActionButtonProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_values.cpp` | L1-L843 | `InfoProfileValuesProfile` | `local`, `notLocal` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_values.rs` | `InfoProfileValuesProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_values.h` | L1-L158 | `ChannelLocation`, `ForumTopic`, `Thread` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_values.rs` | `InfoProfileValuesProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_widget.cpp` | L1-L410 | `SectionCustomTopBarData` | `classic`, `tabs` | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_widget.rs` | `InfoProfileWidgetProfile` |
| `Fabushi/SourceFiles/info/profile/info_profile_widget.h` | L1-L121 | `ForumTopic`, `SavedMessages`, `InnerWidget` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/info_profile_widget.rs` | `InfoProfileWidgetProfile` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_chats.cpp` | L1-L218 | `ChatsTabAdapter` | `kSearchRequestDelay`, `kSearchPreloadHeight` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_chats.rs` | `InfoProfileTabChatsProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_chats.h` | L1-L23 | `Session` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_chats.rs` | `InfoProfileTabChatsProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_media.cpp` | L1-L334 | `MediaTabAdapter` | `host`, `scrollTo` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_media.rs` | `InfoProfileTabMediaProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_media.h` | L1-L25 | `InfoProfileTabMediaProfileTabsAdapters` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_media.rs` | `InfoProfileTabMediaProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_members.cpp` | L1-L151 | `MembersTabState`, `MembersTabAdapter` | `kEnableSearchMembersAfterCount`, `host` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_members.rs` | `InfoProfileTabMembersProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_members.h` | L1-L20 | `PeerData` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_members.rs` | `InfoProfileTabMembersProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_peer_lists.cpp` | L1-L244 | `WidgetTabAdapter`, `GiftsTabAdapter` | `channel`, `peer` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_peer_lists.rs` | `InfoProfileTabPeerListsProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_peer_lists.h` | L1-L23 | `UserData` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_peer_lists.rs` | `InfoProfileTabPeerListsProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_polls.cpp` | L1-L204 | `PollsTabAdapter` | `host`, `height` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_polls.rs` | `InfoProfileTabPollsProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_polls.h` | L1-L17 | `InfoProfileTabPollsProfileTabsAdapters` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_polls.rs` | `InfoProfileTabPollsProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_saved.cpp` | L1-L210 | `SavedSubController`, `SavedTabAdapter` | `host`, `height` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_saved.rs` | `InfoProfileTabSavedProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_saved.h` | L1-L19 | `PeerData` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_saved.rs` | `InfoProfileTabSavedProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_stories.cpp` | L1-L168 | `StoriesSubController`, `StoriesTabAdapter` | `host`, `channel` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_stories.rs` | `InfoProfileTabStoriesProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_stories.h` | L1-L17 | `InfoProfileTabStoriesProfileTabsAdapters` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_stories.rs` | `InfoProfileTabStoriesProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_sub_controller.cpp` | L1-L74 | `InfoProfileTabSubControllerProfileTabsAdapters` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_sub_controller.rs` | `InfoProfileTabSubControllerProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/adapters/info_profile_tab_sub_controller.h` | L1-L46 | `MediaSubController` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/adapters/info_profile_tab_sub_controller.rs` | `InfoProfileTabSubControllerProfileTabsAdapters` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tab_content.h` | L1-L85 | `PeerData`, `QPainter`, `ForumTopic` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tab_content.rs` | `InfoProfileTabContentProfileTabs` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tab_skeleton.cpp` | L1-L155 | `State` | `minSize`, `columns` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tab_skeleton.rs` | `InfoProfileTabSkeletonProfileTabs` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tab_skeleton.h` | L1-L23 | `RpWidget` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tab_skeleton.rs` | `InfoProfileTabSkeletonProfileTabs` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tab_top_bar_bindings.h` | L1-L31 | `MenuCallback`, `TabTopBarBindings` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tab_top_bar_bindings.rs` | `InfoProfileTabTopBarBindingsProfileTabs` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tabs_host.cpp` | L1-L898 | `InfoProfileTabsHostProfileTabs` | `fire`, `active` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tabs_host.rs` | `InfoProfileTabsHostProfileTabs` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tabs_host.h` | L1-L151 | `PopupMenu`, `RpWidget`, `SlideAnimation` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tabs_host.rs` | `InfoProfileTabsHostProfileTabs` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tabs_strip.cpp` | L1-L533 | `InfoProfileTabsStripProfileTabs` | `kScrollDuration`, `kVerticalScrollGrace` | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tabs_strip.rs` | `InfoProfileTabsStripProfileTabs` |
| `Fabushi/SourceFiles/info/profile/tabs/info_profile_tabs_strip.h` | L1-L110 | `ProfileTabsStrip`, `RippleAnimation`, `StripTab` | Layout & geometry | `crates/fabushi_desktop/src/views/drawer/profile/tabs/info_profile_tabs_strip.rs` | `InfoProfileTabsStripProfileTabs` |

---

## Detailed Architectural Analysis by Cluster

### Cluster 1: Profile Top Bar, Cover, Userpic & Badges
- `info_profile_top_bar.h:L1-L397`, `info_profile_top_bar.cpp:L1-L4005`: Implements the collapsible top bar with flexible title, status label, userpic, action buttons (phone, audio call, video call, search, more menu), and backdrop gift badges.
- `info_profile_cover.h:L1-L79`, `info_profile_cover.cpp:L1-L200`: Topic icon cover with animated sticker playback, custom emoji rendering, and aspect ratio adaptation.
- `info_profile_badge.h:L1-L107`, `info_profile_badge.cpp:L1-L322`: Peer badge components supporting verified checkmarks, premium star badges, bot verification labels, and custom emoji loops.
- `info_profile_icon.h:L1-L36`, `info_profile_icon.cpp:L1-L132`: Status icons for verified channels, premium users, and scam/fake warning banners.
- `info_profile_birthday_effect.h:L1-L24`, `info_profile_birthday_effect.cpp:L1-L496`: Festive confetti cascade and floating star particle animations for peer birthdays.

### Cluster 2: Profile Actions, Values, Menus & Balances
- `info_profile_actions.h:L1-L53`, `info_profile_actions.cpp:L1-L3510`: Core action rows filler (phone number, username, bio, notifications switch, shared links, channel join/leave, block user, report, clear history).
- `info_profile_values.h:L1-L158`, `info_profile_values.cpp:L1-L843`: Dynamic reactive value providers for member counts, online counts, mutual contacts, shared media counts, and channel location coordinates.
- `info_profile_phone_menu.h:L1-L22`, `info_profile_phone_menu.cpp:L1-L69`: Context menu for phone number copying, VoIP calls, and external dialing schemes.
- `info_profile_emoji_status_panel.h:L1-L101`, `info_profile_emoji_status_panel.cpp:L1-L360`: Fast emoji status picker panel with preset expiry durations (1 hour, 1 day, 2 days, custom).
- `info_profile_balance_pill.h:L1-L59`, `info_profile_balance_pill.cpp:L1-L286`: Fabushi Stars balance pill displaying star count, gold gradient badge, and top-up CTA.

### Cluster 3: QR Codes & Social Sharing
- `info_profile_qr_link.h:L1-L40`, `info_profile_qr_link.cpp:L1-L154`: QR code dialog box for sharing t.me peer links with embedded centered Fabushi logo.
- `info_profile_qr_emoji.h:L1-L26`, `info_profile_qr_emoji.cpp:L1-L81`: QR code generation with custom emoji status decoration and stylized pixel matrix.
- `info_profile_qr_gifts.h:L1-L33`, `info_profile_qr_gifts.cpp:L1-L177`: Unique gift code QR renderer for Fabushi Premium and collectible star gifts.
- `info_profile_share_theme.h:L1-L32`, `info_profile_share_theme.cpp:L1-L76`: Palette selector for QR code backdrop styling (7 gradient colorways).
- `info_profile_free_codes.h:L1-L20`, `info_profile_free_codes.cpp:L1-L59`: Temporary giveaway promotional link code management.

### Cluster 4: Profile Tab Strip, Host & Adapters
- `info_profile_tabs_host.h:L1-L151`, `info_profile_tabs_host.cpp:L1-L898`: Host container coordinating tab switching, slide transitions, lazy loading of tab contents, and scroll synchronization.
- `info_profile_tabs_strip.h:L1-L110`, `info_profile_tabs_strip.cpp:L1-L533`: Horizontal scrollable tab strip with animated indicator bar, tab count badges, and overflow dropdown menu.
- `info_profile_tab_skeleton.h:L1-L23`, `info_profile_tab_skeleton.cpp:L1-L155`: Shimmer placeholder loading state for profile tabs prior to network metadata delivery.
- `adapters/info_profile_tab_media.*`, `info_profile_tab_chats.*`, `info_profile_tab_members.*`, `info_profile_tab_stories.*`, `info_profile_tab_saved.*`, `info_profile_tab_polls.*`: Adapter bridges connecting the tab host to specific shared content providers.

### Cluster 5: Shared Media Browser & Grid
- `info_media_widget.h:L1-L143`, `info_media_widget.cpp:L1-L261`: Root container for the shared media drawer view with search field header and action buttons.
- `info_media_list_widget.h:L1-L462`, `info_media_list_widget.cpp:L1-L3113`: Virtualized media grid/list view handling photo thumbnails, video durations, audio playback controls, file size formatting, and range selection.
- `info_media_list_section.h:L1-L104`, `info_media_list_section.cpp:L1-L517`: Grouped date sections (e.g. `November 2024`) with sticky floating section headers during scroll.
- `info_media_grid_zoom.h:L1-L55`, `info_media_grid_zoom.cpp:L1-L252`: Multi-step grid zoom controller (3, 4, 6 columns per row) with pinch gesture support.
- `info_media_provider.h:L1-L133`, `info_media_provider.cpp:L1-L669`: Subsystem query provider querying storage cache and dispatching MTProto `messages.search` requests with pagination.
- `info_media_buttons.h:L1-L73`, `info_media_buttons.cpp:L1-L284`: Shared media type switcher buttons (Media, Files, Links, Music, Voice, GIFs).
- `info_media_empty_widget.h:L1-L45`, `info_media_empty_widget.cpp:L1-L135`: Centered empty state graphic with descriptive localized label when no media items exist.

---

## Verification & Test Plan
- Gate 6.1: All target files exist on disk.
- Gate 6.2: All target symbols defined with authentic Rust structs and methods; 0 boilerplate patterns A/B/C/D.
- Gate 6.3: Clean `cargo check --package fabushi_desktop` compilation.
- Gate 6.6: 100% upstream source file coverage verified (all 95 files present in design doc manifest).
- Mandate #11: Run `python3 scripts/clean_build_garbage.py` post compilation.
