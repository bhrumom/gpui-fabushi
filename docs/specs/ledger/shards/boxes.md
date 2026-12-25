# Subsystem Shard: `boxes`

**Total Source Files**: 219  
**Total Source Lines**: 123,670  
**Primary Feature IDs**: TCG-N02, TCG-N03, TCG-N11, TCG-N12  
**JSON Shard Path**: `docs/specs/ledger/shards/boxes.json`  

## Component Inventory & Parity Mapping

| Source Path | Feature ID | Target Symbol | Target Rust / GPUI Path | Lines | Test ID |
|---|---|---|---|---|---|
| `Fabushi/SourceFiles/boxes/about_box.cpp` | `TCG-N03` | `AboutBox` | `crates/fabushi_desktop/src/views/boxes/about_box.rs` | 334 | `tests/test_tcg_n03_about_box.rs` |
| `Fabushi/SourceFiles/boxes/about_box.h` | `TCG-N03` | `AboutBox` | `crates/fabushi_desktop/src/views/boxes/about_box.rs` | 22 | `tests/test_tcg_n03_about_box.rs` |
| `Fabushi/SourceFiles/boxes/about_sponsored_box.cpp` | `TCG-N03` | `AboutSponsoredBox` | `crates/fabushi_desktop/src/views/boxes/about_sponsored_box.rs` | 76 | `tests/test_tcg_n03_about_sponsored_box.rs` |
| `Fabushi/SourceFiles/boxes/about_sponsored_box.h` | `TCG-N03` | `AboutSponsoredBox` | `crates/fabushi_desktop/src/views/boxes/about_sponsored_box.rs` | 16 | `tests/test_tcg_n03_about_sponsored_box.rs` |
| `Fabushi/SourceFiles/boxes/abstract_box.cpp` | `TCG-N03` | `AbstractBox` | `crates/fabushi_desktop/src/views/boxes/abstract_box.rs` | 48 | `tests/test_tcg_n03_abstract_box.rs` |
| `Fabushi/SourceFiles/boxes/abstract_box.h` | `TCG-N03` | `AbstractBox` | `crates/fabushi_desktop/src/views/boxes/abstract_box.rs` | 51 | `tests/test_tcg_n03_abstract_box.rs` |
| `Fabushi/SourceFiles/boxes/add_contact_box.cpp` | `TCG-N03` | `AddContactBox` | `crates/fabushi_desktop/src/views/boxes/add_contact_box.rs` | 1693 | `tests/test_tcg_n03_add_contact_box.rs` |
| `Fabushi/SourceFiles/boxes/add_contact_box.h` | `TCG-N03` | `AddContactBox` | `crates/fabushi_desktop/src/views/boxes/add_contact_box.rs` | 281 | `tests/test_tcg_n03_add_contact_box.rs` |
| `Fabushi/SourceFiles/boxes/add_contact_box.style` | `TCG-N03` | `AddContactBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/add_contact_box_style.rs` | 28 | `tests/test_tcg_n03_add_contact_box.rs` |
| `Fabushi/SourceFiles/boxes/auto_download_box.cpp` | `TCG-N03` | `AutoDownloadBox` | `crates/fabushi_desktop/src/views/boxes/auto_download_box.rs` | 466 | `tests/test_tcg_n03_auto_download_box.rs` |
| `Fabushi/SourceFiles/boxes/auto_download_box.h` | `TCG-N03` | `AutoDownloadBox` | `crates/fabushi_desktop/src/views/boxes/auto_download_box.rs` | 39 | `tests/test_tcg_n03_auto_download_box.rs` |
| `Fabushi/SourceFiles/boxes/auto_lock_box.cpp` | `TCG-N03` | `AutoLockBox` | `crates/fabushi_desktop/src/views/boxes/auto_lock_box.rs` | 151 | `tests/test_tcg_n03_auto_lock_box.rs` |
| `Fabushi/SourceFiles/boxes/auto_lock_box.h` | `TCG-N03` | `AutoLockBox` | `crates/fabushi_desktop/src/views/boxes/auto_lock_box.rs` | 28 | `tests/test_tcg_n03_auto_lock_box.rs` |
| `Fabushi/SourceFiles/boxes/background_box.cpp` | `TCG-N03` | `BackgroundBox` | `crates/fabushi_desktop/src/views/boxes/background_box.rs` | 860 | `tests/test_tcg_n03_background_box.rs` |
| `Fabushi/SourceFiles/boxes/background_box.h` | `TCG-N03` | `BackgroundBox` | `crates/fabushi_desktop/src/views/boxes/background_box.rs` | 50 | `tests/test_tcg_n03_background_box.rs` |
| `Fabushi/SourceFiles/boxes/background_preview_box.cpp` | `TCG-N03` | `BackgroundPreviewBox` | `crates/fabushi_desktop/src/views/boxes/background_preview_box.rs` | 1173 | `tests/test_tcg_n03_background_preview_box.rs` |
| `Fabushi/SourceFiles/boxes/background_preview_box.h` | `TCG-N03` | `BackgroundPreviewBox` | `crates/fabushi_desktop/src/views/boxes/background_preview_box.rs` | 149 | `tests/test_tcg_n03_background_preview_box.rs` |
| `Fabushi/SourceFiles/boxes/background_preview_box.style` | `TCG-N03` | `BackgroundPreviewBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/background_preview_box_style.rs` | 56 | `tests/test_tcg_n03_background_preview_box.rs` |
| `Fabushi/SourceFiles/boxes/boxes.style` | `TCG-N03` | `BoxesStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/boxes_style.rs` | 773 | `tests/test_tcg_n03_boxes.rs` |
| `Fabushi/SourceFiles/boxes/choose_filter_box.cpp` | `TCG-N37` | `ChooseFilterBox` | `crates/fabushi_desktop/src/views/boxes/choose_filter_box.rs` | 622 | `tests/test_tcg_n37_choose_filter_box.rs` |
| `Fabushi/SourceFiles/boxes/choose_filter_box.h` | `TCG-N37` | `ChooseFilterBox` | `crates/fabushi_desktop/src/views/boxes/choose_filter_box.rs` | 72 | `tests/test_tcg_n37_choose_filter_box.rs` |
| `Fabushi/SourceFiles/boxes/compose_ai_box.cpp` | `TCG-N03` | `ComposeAiBox` | `crates/fabushi_desktop/src/views/boxes/compose_ai_box.rs` | 2615 | `tests/test_tcg_n03_compose_ai_box.rs` |
| `Fabushi/SourceFiles/boxes/compose_ai_box.h` | `TCG-N03` | `ComposeAiBox` | `crates/fabushi_desktop/src/views/boxes/compose_ai_box.rs` | 46 | `tests/test_tcg_n03_compose_ai_box.rs` |
| `Fabushi/SourceFiles/boxes/compose_ai_box.style` | `TCG-N03` | `ComposeAiBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/compose_ai_box_style.rs` | 190 | `tests/test_tcg_n03_compose_ai_box.rs` |
| `Fabushi/SourceFiles/boxes/connection_box.cpp` | `TCG-N35` | `ConnectionBox` | `crates/fabushi_desktop/src/views/boxes/connection_box.rs` | 2624 | `tests/test_tcg_n35_connection_box.rs` |
| `Fabushi/SourceFiles/boxes/connection_box.h` | `TCG-N35` | `ConnectionBox` | `crates/fabushi_desktop/src/views/boxes/connection_box.rs` | 151 | `tests/test_tcg_n35_connection_box.rs` |
| `Fabushi/SourceFiles/boxes/connection_box.style` | `TCG-N35` | `ConnectionBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/connection_box_style.rs` | 89 | `tests/test_tcg_n35_connection_box.rs` |
| `Fabushi/SourceFiles/boxes/create_ai_box.cpp` | `TCG-N03` | `CreateAiBox` | `crates/fabushi_desktop/src/views/boxes/create_ai_box.rs` | 664 | `tests/test_tcg_n03_create_ai_box.rs` |
| `Fabushi/SourceFiles/boxes/create_ai_box.h` | `TCG-N03` | `CreateAiBox` | `crates/fabushi_desktop/src/views/boxes/create_ai_box.rs` | 40 | `tests/test_tcg_n03_create_ai_box.rs` |
| `Fabushi/SourceFiles/boxes/create_ai_tone_box.cpp` | `TCG-N03` | `CreateAiToneBox` | `crates/fabushi_desktop/src/views/boxes/create_ai_tone_box.rs` | 749 | `tests/test_tcg_n03_create_ai_tone_box.rs` |
| `Fabushi/SourceFiles/boxes/create_ai_tone_box.h` | `TCG-N03` | `CreateAiToneBox` | `crates/fabushi_desktop/src/views/boxes/create_ai_tone_box.rs` | 60 | `tests/test_tcg_n03_create_ai_tone_box.rs` |
| `Fabushi/SourceFiles/boxes/create_poll_box.cpp` | `TCG-N16` | `CreatePollBox` | `crates/fabushi_desktop/src/views/boxes/create_poll_box.rs` | 3453 | `tests/test_tcg_n16_create_poll_box.rs` |
| `Fabushi/SourceFiles/boxes/create_poll_box.h` | `TCG-N16` | `CreatePollBox` | `crates/fabushi_desktop/src/views/boxes/create_poll_box.rs` | 98 | `tests/test_tcg_n16_create_poll_box.rs` |
| `Fabushi/SourceFiles/boxes/delete_messages_box.cpp` | `TCG-N03` | `DeleteMessagesBox` | `crates/fabushi_desktop/src/views/boxes/delete_messages_box.rs` | 587 | `tests/test_tcg_n03_delete_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/delete_messages_box.h` | `TCG-N03` | `DeleteMessagesBox` | `crates/fabushi_desktop/src/views/boxes/delete_messages_box.rs` | 88 | `tests/test_tcg_n03_delete_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/dictionaries_manager.cpp` | `TCG-N03` | `DictionariesManager` | `crates/fabushi_desktop/src/views/boxes/dictionaries_manager.rs` | 465 | `tests/test_tcg_n03_dictionaries_manager.rs` |
| `Fabushi/SourceFiles/boxes/dictionaries_manager.h` | `TCG-N03` | `DictionariesManager` | `crates/fabushi_desktop/src/views/boxes/dictionaries_manager.rs` | 36 | `tests/test_tcg_n03_dictionaries_manager.rs` |
| `Fabushi/SourceFiles/boxes/download_path_box.cpp` | `TCG-N03` | `DownloadPathBox` | `crates/fabushi_desktop/src/views/boxes/download_path_box.rs` | 159 | `tests/test_tcg_n03_download_path_box.rs` |
| `Fabushi/SourceFiles/boxes/download_path_box.h` | `TCG-N03` | `DownloadPathBox` | `crates/fabushi_desktop/src/views/boxes/download_path_box.rs` | 59 | `tests/test_tcg_n03_download_path_box.rs` |
| `Fabushi/SourceFiles/boxes/edit_caption_box.cpp` | `TCG-N03` | `EditCaptionBox` | `crates/fabushi_desktop/src/views/boxes/edit_caption_box.rs` | 1397 | `tests/test_tcg_n03_edit_caption_box.rs` |
| `Fabushi/SourceFiles/boxes/edit_caption_box.h` | `TCG-N03` | `EditCaptionBox` | `crates/fabushi_desktop/src/views/boxes/edit_caption_box.rs` | 173 | `tests/test_tcg_n03_edit_caption_box.rs` |
| `Fabushi/SourceFiles/boxes/edit_privacy_box.cpp` | `TCG-N33` | `EditPrivacyBox` | `crates/fabushi_desktop/src/views/boxes/edit_privacy_box.rs` | 1416 | `tests/test_tcg_n33_edit_privacy_box.rs` |
| `Fabushi/SourceFiles/boxes/edit_privacy_box.h` | `TCG-N33` | `EditPrivacyBox` | `crates/fabushi_desktop/src/views/boxes/edit_privacy_box.rs` | 192 | `tests/test_tcg_n33_edit_privacy_box.rs` |
| `Fabushi/SourceFiles/boxes/edit_todo_list_box.cpp` | `TCG-N03` | `EditTodoListBox` | `crates/fabushi_desktop/src/views/boxes/edit_todo_list_box.rs` | 1307 | `tests/test_tcg_n03_edit_todo_list_box.rs` |
| `Fabushi/SourceFiles/boxes/edit_todo_list_box.h` | `TCG-N03` | `EditTodoListBox` | `crates/fabushi_desktop/src/views/boxes/edit_todo_list_box.rs` | 112 | `tests/test_tcg_n03_edit_todo_list_box.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_box.cpp` | `TCG-N37` | `EditFilterBoxFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_box.rs` | 1178 | `tests/test_tcg_n37_edit_filter_box.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_box.h` | `TCG-N37` | `EditFilterBoxFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_box.rs` | 31 | `tests/test_tcg_n37_edit_filter_box.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_chats_list.cpp` | `TCG-N37` | `EditFilterChatsListFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_chats_list.rs` | 574 | `tests/test_tcg_n37_edit_filter_chats_list.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_chats_list.h` | `TCG-N37` | `EditFilterChatsListFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_chats_list.rs` | 89 | `tests/test_tcg_n37_edit_filter_chats_list.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_chats_preview.cpp` | `TCG-N37` | `EditFilterChatsPreviewFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_chats_preview.rs` | 211 | `tests/test_tcg_n37_edit_filter_chats_preview.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_chats_preview.h` | `TCG-N37` | `EditFilterChatsPreviewFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_chats_preview.rs` | 64 | `tests/test_tcg_n37_edit_filter_chats_preview.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_links.cpp` | `TCG-N37` | `EditFilterLinksFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_links.rs` | 1211 | `tests/test_tcg_n37_edit_filter_links.rs` |
| `Fabushi/SourceFiles/boxes/filters/edit_filter_links.h` | `TCG-N37` | `EditFilterLinksFilters` | `crates/fabushi_desktop/src/views/boxes/filters/edit_filter_links.rs` | 63 | `tests/test_tcg_n37_edit_filter_links.rs` |
| `Fabushi/SourceFiles/boxes/gift_credits_box.cpp` | `TCG-N15` | `GiftCreditsBox` | `crates/fabushi_desktop/src/views/boxes/gift_credits_box.rs` | 249 | `tests/test_tcg_n15_gift_credits_box.rs` |
| `Fabushi/SourceFiles/boxes/gift_credits_box.h` | `TCG-N15` | `GiftCreditsBox` | `crates/fabushi_desktop/src/views/boxes/gift_credits_box.rs` | 20 | `tests/test_tcg_n15_gift_credits_box.rs` |
| `Fabushi/SourceFiles/boxes/gift_premium_box.cpp` | `TCG-N15` | `GiftPremiumBox` | `crates/fabushi_desktop/src/views/boxes/gift_premium_box.rs` | 2345 | `tests/test_tcg_n15_gift_premium_box.rs` |
| `Fabushi/SourceFiles/boxes/gift_premium_box.h` | `TCG-N15` | `GiftPremiumBox` | `crates/fabushi_desktop/src/views/boxes/gift_premium_box.rs` | 114 | `tests/test_tcg_n15_gift_premium_box.rs` |
| `Fabushi/SourceFiles/boxes/keys_legend.cpp` | `TCG-N03` | `KeysLegend` | `crates/fabushi_desktop/src/views/boxes/keys_legend.rs` | 779 | `tests/test_tcg_n03_keys_legend.rs` |
| `Fabushi/SourceFiles/boxes/keys_legend.h` | `TCG-N03` | `KeysLegend` | `crates/fabushi_desktop/src/views/boxes/keys_legend.rs` | 25 | `tests/test_tcg_n03_keys_legend.rs` |
| `Fabushi/SourceFiles/boxes/keys_legend.style` | `TCG-N03` | `KeysLegendStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/keys_legend_style.rs` | 52 | `tests/test_tcg_n03_keys_legend.rs` |
| `Fabushi/SourceFiles/boxes/language_box.cpp` | `TCG-N44` | `LanguageBox` | `crates/fabushi_desktop/src/views/boxes/language_box.rs` | 1736 | `tests/test_tcg_n44_language_box.rs` |
| `Fabushi/SourceFiles/boxes/language_box.h` | `TCG-N44` | `LanguageBox` | `crates/fabushi_desktop/src/views/boxes/language_box.rs` | 57 | `tests/test_tcg_n44_language_box.rs` |
| `Fabushi/SourceFiles/boxes/max_invite_box.cpp` | `TCG-N03` | `MaxInviteBox` | `crates/fabushi_desktop/src/views/boxes/max_invite_box.rs` | 157 | `tests/test_tcg_n03_max_invite_box.rs` |
| `Fabushi/SourceFiles/boxes/max_invite_box.h` | `TCG-N03` | `MaxInviteBox` | `crates/fabushi_desktop/src/views/boxes/max_invite_box.rs` | 39 | `tests/test_tcg_n03_max_invite_box.rs` |
| `Fabushi/SourceFiles/boxes/moderate_messages_box.cpp` | `TCG-N03` | `ModerateMessagesBox` | `crates/fabushi_desktop/src/views/boxes/moderate_messages_box.rs` | 1830 | `tests/test_tcg_n03_moderate_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/moderate_messages_box.h` | `TCG-N03` | `ModerateMessagesBox` | `crates/fabushi_desktop/src/views/boxes/moderate_messages_box.rs` | 58 | `tests/test_tcg_n03_moderate_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/moderate_messages_box.style` | `TCG-N03` | `ModerateMessagesBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/moderate_messages_box_style.rs` | 46 | `tests/test_tcg_n03_moderate_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/music_attach_box.cpp` | `TCG-N03` | `MusicAttachBox` | `crates/fabushi_desktop/src/views/boxes/music_attach_box.rs` | 2531 | `tests/test_tcg_n03_music_attach_box.rs` |
| `Fabushi/SourceFiles/boxes/music_attach_box.h` | `TCG-N03` | `MusicAttachBox` | `crates/fabushi_desktop/src/views/boxes/music_attach_box.rs` | 28 | `tests/test_tcg_n03_music_attach_box.rs` |
| `Fabushi/SourceFiles/boxes/passcode_box.cpp` | `TCG-N02` | `PasscodeBox` | `crates/fabushi_desktop/src/views/boxes/passcode_box.rs` | 1732 | `tests/test_tcg_n02_passcode_box.rs` |
| `Fabushi/SourceFiles/boxes/passcode_box.h` | `TCG-N02` | `PasscodeBox` | `crates/fabushi_desktop/src/views/boxes/passcode_box.rs` | 276 | `tests/test_tcg_n02_passcode_box.rs` |
| `Fabushi/SourceFiles/boxes/passcode_box.style` | `TCG-N02` | `PasscodeBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/passcode_box_style.rs` | 39 | `tests/test_tcg_n02_passcode_box.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_box.cpp` | `TCG-N11` | `PeerListBox` | `crates/fabushi_desktop/src/views/boxes/peer_list_box.rs` | 2901 | `tests/test_tcg_n11_peer_list_box.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_box.h` | `TCG-N11` | `PeerListBox` | `crates/fabushi_desktop/src/views/boxes/peer_list_box.rs` | 1280 | `tests/test_tcg_n11_peer_list_box.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_controllers.cpp` | `TCG-N11` | `PeerListControllers` | `crates/fabushi_desktop/src/views/boxes/peer_list_controllers.rs` | 1651 | `tests/test_tcg_n11_peer_list_controllers.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_controllers.h` | `TCG-N11` | `PeerListControllers` | `crates/fabushi_desktop/src/views/boxes/peer_list_controllers.rs` | 485 | `tests/test_tcg_n11_peer_list_controllers.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_section_headers.cpp` | `TCG-N11` | `PeerListSectionHeaders` | `crates/fabushi_desktop/src/views/boxes/peer_list_section_headers.rs` | 88 | `tests/test_tcg_n11_peer_list_section_headers.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_section_headers.h` | `TCG-N11` | `PeerListSectionHeaders` | `crates/fabushi_desktop/src/views/boxes/peer_list_section_headers.rs` | 49 | `tests/test_tcg_n11_peer_list_section_headers.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_section_index.cpp` | `TCG-N11` | `PeerListSectionIndex` | `crates/fabushi_desktop/src/views/boxes/peer_list_section_index.rs` | 290 | `tests/test_tcg_n11_peer_list_section_index.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_section_index.h` | `TCG-N11` | `PeerListSectionIndex` | `crates/fabushi_desktop/src/views/boxes/peer_list_section_index.rs` | 67 | `tests/test_tcg_n11_peer_list_section_index.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_section_index.style` | `TCG-N11` | `PeerListSectionIndexStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/peer_list_section_index_style.rs` | 17 | `tests/test_tcg_n11_peer_list_section_index.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_widgets.cpp` | `TCG-N11` | `PeerListWidgets` | `crates/fabushi_desktop/src/views/boxes/peer_list_widgets.rs` | 397 | `tests/test_tcg_n11_peer_list_widgets.rs` |
| `Fabushi/SourceFiles/boxes/peer_list_widgets.h` | `TCG-N11` | `PeerListWidgets` | `crates/fabushi_desktop/src/views/boxes/peer_list_widgets.rs` | 110 | `tests/test_tcg_n11_peer_list_widgets.rs` |
| `Fabushi/SourceFiles/boxes/peer_lists_box.cpp` | `TCG-N11` | `PeerListsBox` | `crates/fabushi_desktop/src/views/boxes/peer_lists_box.rs` | 462 | `tests/test_tcg_n11_peer_lists_box.rs` |
| `Fabushi/SourceFiles/boxes/peer_lists_box.h` | `TCG-N11` | `PeerListsBox` | `crates/fabushi_desktop/src/views/boxes/peer_lists_box.rs` | 113 | `tests/test_tcg_n11_peer_lists_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/add_bot_to_chat_box.cpp` | `TCG-N27` | `AddBotToChatBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/add_bot_to_chat_box.rs` | 423 | `tests/test_tcg_n27_add_bot_to_chat_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/add_bot_to_chat_box.h` | `TCG-N27` | `AddBotToChatBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/add_bot_to_chat_box.rs` | 84 | `tests/test_tcg_n27_add_bot_to_chat_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/add_participants_box.cpp` | `TCG-N11` | `AddParticipantsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/add_participants_box.rs` | 2095 | `tests/test_tcg_n11_add_participants_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/add_participants_box.h` | `TCG-N11` | `AddParticipantsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/add_participants_box.rs` | 230 | `tests/test_tcg_n11_add_participants_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/add_to_community_box.cpp` | `TCG-N11` | `AddToCommunityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/add_to_community_box.rs` | 491 | `tests/test_tcg_n11_add_to_community_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/add_to_community_box.h` | `TCG-N11` | `AddToCommunityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/add_to_community_box.rs` | 25 | `tests/test_tcg_n11_add_to_community_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/channel_ownership_transfer.cpp` | `TCG-N12` | `ChannelOwnershipTransferPeers` | `crates/fabushi_desktop/src/views/boxes/peers/channel_ownership_transfer.rs` | 147 | `tests/test_tcg_n12_channel_ownership_transfer.rs` |
| `Fabushi/SourceFiles/boxes/peers/channel_ownership_transfer.h` | `TCG-N12` | `ChannelOwnershipTransferPeers` | `crates/fabushi_desktop/src/views/boxes/peers/channel_ownership_transfer.rs` | 46 | `tests/test_tcg_n12_channel_ownership_transfer.rs` |
| `Fabushi/SourceFiles/boxes/peers/choose_peer_box.cpp` | `TCG-N11` | `ChoosePeerBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/choose_peer_box.rs` | 581 | `tests/test_tcg_n11_choose_peer_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/choose_peer_box.h` | `TCG-N11` | `ChoosePeerBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/choose_peer_box.rs` | 37 | `tests/test_tcg_n11_choose_peer_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/community_box.cpp` | `TCG-N11` | `CommunityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/community_box.rs` | 824 | `tests/test_tcg_n11_community_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/community_box.h` | `TCG-N11` | `CommunityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/community_box.rs` | 69 | `tests/test_tcg_n11_community_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/community_pending_requests_box.cpp` | `TCG-N11` | `CommunityPendingRequestsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/community_pending_requests_box.rs` | 22 | `tests/test_tcg_n11_community_pending_requests_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/community_pending_requests_box.h` | `TCG-N11` | `CommunityPendingRequestsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/community_pending_requests_box.rs` | 18 | `tests/test_tcg_n11_community_pending_requests_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/create_managed_bot_box.cpp` | `TCG-N27` | `CreateManagedBotBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/create_managed_bot_box.rs` | 522 | `tests/test_tcg_n27_create_managed_bot_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/create_managed_bot_box.h` | `TCG-N27` | `CreateManagedBotBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/create_managed_bot_box.rs` | 34 | `tests/test_tcg_n27_create_managed_bot_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_contact_box.cpp` | `TCG-N11` | `EditContactBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_contact_box.rs` | 969 | `tests/test_tcg_n11_edit_contact_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_contact_box.h` | `TCG-N11` | `EditContactBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_contact_box.rs` | 26 | `tests/test_tcg_n11_edit_contact_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_discussion_link_box.cpp` | `TCG-N11` | `EditDiscussionLinkBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_discussion_link_box.rs` | 363 | `tests/test_tcg_n11_edit_discussion_link_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_discussion_link_box.h` | `TCG-N11` | `EditDiscussionLinkBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_discussion_link_box.rs` | 34 | `tests/test_tcg_n11_edit_discussion_link_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_forum_topic_box.cpp` | `TCG-N13` | `EditForumTopicBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_forum_topic_box.rs` | 608 | `tests/test_tcg_n13_edit_forum_topic_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_forum_topic_box.h` | `TCG-N13` | `EditForumTopicBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_forum_topic_box.rs` | 41 | `tests/test_tcg_n13_edit_forum_topic_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_members_visible.cpp` | `TCG-N11` | `EditMembersVisiblePeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_members_visible.rs` | 82 | `tests/test_tcg_n11_edit_members_visible.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_members_visible.h` | `TCG-N11` | `EditMembersVisiblePeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_members_visible.rs` | 19 | `tests/test_tcg_n11_edit_members_visible.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_participant_box.cpp` | `TCG-N11` | `EditParticipantBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_participant_box.rs` | 1279 | `tests/test_tcg_n11_edit_participant_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_participant_box.h` | `TCG-N11` | `EditParticipantBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_participant_box.rs` | 184 | `tests/test_tcg_n11_edit_participant_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_participants_box.cpp` | `TCG-N11` | `EditParticipantsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_participants_box.rs` | 3058 | `tests/test_tcg_n11_edit_participants_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_participants_box.h` | `TCG-N11` | `EditParticipantsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_participants_box.rs` | 409 | `tests/test_tcg_n11_edit_participants_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_color_box.cpp` | `TCG-N11` | `EditPeerColorBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_color_box.rs` | 2834 | `tests/test_tcg_n11_edit_peer_color_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_color_box.h` | `TCG-N11` | `EditPeerColorBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_color_box.rs` | 79 | `tests/test_tcg_n11_edit_peer_color_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_common.h` | `TCG-N11` | `EditPeerCommonPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_common.rs` | 19 | `tests/test_tcg_n11_edit_peer_common.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_history_visibility_box.cpp` | `TCG-N11` | `EditPeerHistoryVisibilityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_history_visibility_box.rs` | 107 | `tests/test_tcg_n11_edit_peer_history_visibility_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_history_visibility_box.h` | `TCG-N11` | `EditPeerHistoryVisibilityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_history_visibility_box.rs` | 23 | `tests/test_tcg_n11_edit_peer_history_visibility_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_info_box.cpp` | `TCG-N11` | `EditPeerInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_info_box.rs` | 3279 | `tests/test_tcg_n11_edit_peer_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_info_box.h` | `TCG-N11` | `EditPeerInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_info_box.rs` | 69 | `tests/test_tcg_n11_edit_peer_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_invite_link.cpp` | `TCG-N11` | `EditPeerInviteLinkPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_invite_link.rs` | 1679 | `tests/test_tcg_n11_edit_peer_invite_link.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_invite_link.h` | `TCG-N11` | `EditPeerInviteLinkPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_invite_link.rs` | 85 | `tests/test_tcg_n11_edit_peer_invite_link.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_invite_links.cpp` | `TCG-N11` | `EditPeerInviteLinksPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_invite_links.rs` | 1085 | `tests/test_tcg_n11_edit_peer_invite_links.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_invite_links.h` | `TCG-N11` | `EditPeerInviteLinksPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_invite_links.rs` | 27 | `tests/test_tcg_n11_edit_peer_invite_links.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_members.style` | `TCG-N11` | `EditPeerMembersPeersStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/edit_peer_members_style.rs` | 127 | `tests/test_tcg_n11_edit_peer_members.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_permissions_box.cpp` | `TCG-N11` | `EditPeerPermissionsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_permissions_box.rs` | 1571 | `tests/test_tcg_n11_edit_peer_permissions_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_permissions_box.h` | `TCG-N11` | `EditPeerPermissionsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_permissions_box.rs` | 135 | `tests/test_tcg_n11_edit_peer_permissions_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_reactions.cpp` | `TCG-N14` | `EditPeerReactionsPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_reactions.rs` | 1037 | `tests/test_tcg_n14_edit_peer_reactions.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_reactions.h` | `TCG-N14` | `EditPeerReactionsPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_reactions.rs` | 42 | `tests/test_tcg_n14_edit_peer_reactions.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_requests_box.cpp` | `TCG-N11` | `EditPeerRequestsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_requests_box.rs` | 768 | `tests/test_tcg_n11_edit_peer_requests_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_requests_box.h` | `TCG-N11` | `EditPeerRequestsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_requests_box.rs` | 149 | `tests/test_tcg_n11_edit_peer_requests_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_type_box.cpp` | `TCG-N11` | `EditPeerTypeBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_type_box.rs` | 963 | `tests/test_tcg_n11_edit_peer_type_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_type_box.h` | `TCG-N11` | `EditPeerTypeBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_type_box.rs` | 80 | `tests/test_tcg_n11_edit_peer_type_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_usernames_list.cpp` | `TCG-N11` | `EditPeerUsernamesListPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_usernames_list.rs` | 442 | `tests/test_tcg_n11_edit_peer_usernames_list.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_peer_usernames_list.h` | `TCG-N11` | `EditPeerUsernamesListPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_peer_usernames_list.rs` | 57 | `tests/test_tcg_n11_edit_peer_usernames_list.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_tag_control.cpp` | `TCG-N11` | `EditTagControlPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_tag_control.rs` | 417 | `tests/test_tcg_n11_edit_tag_control.rs` |
| `Fabushi/SourceFiles/boxes/peers/edit_tag_control.h` | `TCG-N11` | `EditTagControlPeers` | `crates/fabushi_desktop/src/views/boxes/peers/edit_tag_control.rs` | 50 | `tests/test_tcg_n11_edit_tag_control.rs` |
| `Fabushi/SourceFiles/boxes/peers/manage_community_box.cpp` | `TCG-N11` | `ManageCommunityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/manage_community_box.rs` | 354 | `tests/test_tcg_n11_manage_community_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/manage_community_box.h` | `TCG-N11` | `ManageCommunityBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/manage_community_box.rs` | 18 | `tests/test_tcg_n11_manage_community_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/peer_short_info_box.cpp` | `TCG-N11` | `PeerShortInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/peer_short_info_box.rs` | 935 | `tests/test_tcg_n11_peer_short_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/peer_short_info_box.h` | `TCG-N11` | `PeerShortInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/peer_short_info_box.rs` | 213 | `tests/test_tcg_n11_peer_short_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/prepare_short_info_box.cpp` | `TCG-N11` | `PrepareShortInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/prepare_short_info_box.rs` | 571 | `tests/test_tcg_n11_prepare_short_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/prepare_short_info_box.h` | `TCG-N11` | `PrepareShortInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/prepare_short_info_box.rs` | 68 | `tests/test_tcg_n11_prepare_short_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/replace_boost_box.cpp` | `TCG-N11` | `ReplaceBoostBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/replace_boost_box.rs` | 1116 | `tests/test_tcg_n11_replace_boost_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/replace_boost_box.h` | `TCG-N11` | `ReplaceBoostBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/replace_boost_box.rs` | 98 | `tests/test_tcg_n11_replace_boost_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/tag_info_box.cpp` | `TCG-N11` | `TagInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/tag_info_box.rs` | 531 | `tests/test_tcg_n11_tag_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/tag_info_box.h` | `TCG-N11` | `TagInfoBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/tag_info_box.rs` | 27 | `tests/test_tcg_n11_tag_info_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/toggle_topics_box.cpp` | `TCG-N13` | `ToggleTopicsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/toggle_topics_box.rs` | 228 | `tests/test_tcg_n13_toggle_topics_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/toggle_topics_box.h` | `TCG-N13` | `ToggleTopicsBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/toggle_topics_box.rs` | 20 | `tests/test_tcg_n13_toggle_topics_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/verify_peers_box.cpp` | `TCG-N11` | `VerifyPeersBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/verify_peers_box.rs` | 344 | `tests/test_tcg_n11_verify_peers_box.rs` |
| `Fabushi/SourceFiles/boxes/peers/verify_peers_box.h` | `TCG-N11` | `VerifyPeersBoxPeers` | `crates/fabushi_desktop/src/views/boxes/peers/verify_peers_box.rs` | 36 | `tests/test_tcg_n11_verify_peers_box.rs` |
| `Fabushi/SourceFiles/boxes/phone_banned_box.cpp` | `TCG-N03` | `PhoneBannedBox` | `crates/fabushi_desktop/src/views/boxes/phone_banned_box.rs` | 73 | `tests/test_tcg_n03_phone_banned_box.rs` |
| `Fabushi/SourceFiles/boxes/phone_banned_box.h` | `TCG-N03` | `PhoneBannedBox` | `crates/fabushi_desktop/src/views/boxes/phone_banned_box.rs` | 20 | `tests/test_tcg_n03_phone_banned_box.rs` |
| `Fabushi/SourceFiles/boxes/pin_messages_box.cpp` | `TCG-N03` | `PinMessagesBox` | `crates/fabushi_desktop/src/views/boxes/pin_messages_box.rs` | 140 | `tests/test_tcg_n03_pin_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/pin_messages_box.h` | `TCG-N03` | `PinMessagesBox` | `crates/fabushi_desktop/src/views/boxes/pin_messages_box.rs` | 16 | `tests/test_tcg_n03_pin_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/polls.style` | `TCG-N16` | `PollsStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/polls_style.rs` | 308 | `tests/test_tcg_n16_polls.rs` |
| `Fabushi/SourceFiles/boxes/premium_limits_box.cpp` | `TCG-N03` | `PremiumLimitsBox` | `crates/fabushi_desktop/src/views/boxes/premium_limits_box.rs` | 1198 | `tests/test_tcg_n03_premium_limits_box.rs` |
| `Fabushi/SourceFiles/boxes/premium_limits_box.h` | `TCG-N03` | `PremiumLimitsBox` | `crates/fabushi_desktop/src/views/boxes/premium_limits_box.rs` | 85 | `tests/test_tcg_n03_premium_limits_box.rs` |
| `Fabushi/SourceFiles/boxes/premium_preview_box.cpp` | `TCG-N03` | `PremiumPreviewBox` | `crates/fabushi_desktop/src/views/boxes/premium_preview_box.rs` | 1855 | `tests/test_tcg_n03_premium_preview_box.rs` |
| `Fabushi/SourceFiles/boxes/premium_preview_box.h` | `TCG-N03` | `PremiumPreviewBox` | `crates/fabushi_desktop/src/views/boxes/premium_preview_box.rs` | 120 | `tests/test_tcg_n03_premium_preview_box.rs` |
| `Fabushi/SourceFiles/boxes/preview_ai_tone_box.cpp` | `TCG-N03` | `PreviewAiToneBox` | `crates/fabushi_desktop/src/views/boxes/preview_ai_tone_box.rs` | 632 | `tests/test_tcg_n03_preview_ai_tone_box.rs` |
| `Fabushi/SourceFiles/boxes/preview_ai_tone_box.h` | `TCG-N03` | `PreviewAiToneBox` | `crates/fabushi_desktop/src/views/boxes/preview_ai_tone_box.rs` | 32 | `tests/test_tcg_n03_preview_ai_tone_box.rs` |
| `Fabushi/SourceFiles/boxes/reactions_settings_box.cpp` | `TCG-N14` | `ReactionsSettingsBox` | `crates/fabushi_desktop/src/views/boxes/reactions_settings_box.rs` | 995 | `tests/test_tcg_n14_reactions_settings_box.rs` |
| `Fabushi/SourceFiles/boxes/reactions_settings_box.h` | `TCG-N14` | `ReactionsSettingsBox` | `crates/fabushi_desktop/src/views/boxes/reactions_settings_box.rs` | 42 | `tests/test_tcg_n14_reactions_settings_box.rs` |
| `Fabushi/SourceFiles/boxes/report_messages_box.cpp` | `TCG-N03` | `ReportMessagesBox` | `crates/fabushi_desktop/src/views/boxes/report_messages_box.rs` | 246 | `tests/test_tcg_n03_report_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/report_messages_box.h` | `TCG-N03` | `ReportMessagesBox` | `crates/fabushi_desktop/src/views/boxes/report_messages_box.rs` | 43 | `tests/test_tcg_n03_report_messages_box.rs` |
| `Fabushi/SourceFiles/boxes/ringtones_box.cpp` | `TCG-N03` | `RingtonesBox` | `crates/fabushi_desktop/src/views/boxes/ringtones_box.rs` | 393 | `tests/test_tcg_n03_ringtones_box.rs` |
| `Fabushi/SourceFiles/boxes/ringtones_box.h` | `TCG-N03` | `RingtonesBox` | `crates/fabushi_desktop/src/views/boxes/ringtones_box.rs` | 38 | `tests/test_tcg_n03_ringtones_box.rs` |
| `Fabushi/SourceFiles/boxes/select_future_owner_box.cpp` | `TCG-N03` | `SelectFutureOwnerBox` | `crates/fabushi_desktop/src/views/boxes/select_future_owner_box.rs` | 525 | `tests/test_tcg_n03_select_future_owner_box.rs` |
| `Fabushi/SourceFiles/boxes/select_future_owner_box.h` | `TCG-N03` | `SelectFutureOwnerBox` | `crates/fabushi_desktop/src/views/boxes/select_future_owner_box.rs` | 22 | `tests/test_tcg_n03_select_future_owner_box.rs` |
| `Fabushi/SourceFiles/boxes/self_destruction_box.cpp` | `TCG-N03` | `SelfDestructionBox` | `crates/fabushi_desktop/src/views/boxes/self_destruction_box.rs` | 231 | `tests/test_tcg_n03_self_destruction_box.rs` |
| `Fabushi/SourceFiles/boxes/self_destruction_box.h` | `TCG-N03` | `SelfDestructionBox` | `crates/fabushi_desktop/src/views/boxes/self_destruction_box.rs` | 52 | `tests/test_tcg_n03_self_destruction_box.rs` |
| `Fabushi/SourceFiles/boxes/send_credits_box.cpp` | `TCG-N03` | `SendCreditsBox` | `crates/fabushi_desktop/src/views/boxes/send_credits_box.rs` | 603 | `tests/test_tcg_n03_send_credits_box.rs` |
| `Fabushi/SourceFiles/boxes/send_credits_box.h` | `TCG-N03` | `SendCreditsBox` | `crates/fabushi_desktop/src/views/boxes/send_credits_box.rs` | 66 | `tests/test_tcg_n03_send_credits_box.rs` |
| `Fabushi/SourceFiles/boxes/send_files_box.cpp` | `TCG-N03` | `SendFilesBox` | `crates/fabushi_desktop/src/views/boxes/send_files_box.rs` | 2998 | `tests/test_tcg_n03_send_files_box.rs` |
| `Fabushi/SourceFiles/boxes/send_files_box.h` | `TCG-N03` | `SendFilesBox` | `crates/fabushi_desktop/src/views/boxes/send_files_box.rs` | 384 | `tests/test_tcg_n03_send_files_box.rs` |
| `Fabushi/SourceFiles/boxes/send_files_box_reply_header.cpp` | `TCG-N03` | `SendFilesBoxReplyHeader` | `crates/fabushi_desktop/src/views/boxes/send_files_box_reply_header.rs` | 375 | `tests/test_tcg_n03_send_files_box_reply_header.rs` |
| `Fabushi/SourceFiles/boxes/send_files_box_reply_header.h` | `TCG-N03` | `SendFilesBoxReplyHeader` | `crates/fabushi_desktop/src/views/boxes/send_files_box_reply_header.rs` | 78 | `tests/test_tcg_n03_send_files_box_reply_header.rs` |
| `Fabushi/SourceFiles/boxes/send_gif_with_caption_box.cpp` | `TCG-N15` | `SendGifWithCaptionBox` | `crates/fabushi_desktop/src/views/boxes/send_gif_with_caption_box.rs` | 790 | `tests/test_tcg_n15_send_gif_with_caption_box.rs` |
| `Fabushi/SourceFiles/boxes/send_gif_with_caption_box.h` | `TCG-N15` | `SendGifWithCaptionBox` | `crates/fabushi_desktop/src/views/boxes/send_gif_with_caption_box.rs` | 70 | `tests/test_tcg_n15_send_gif_with_caption_box.rs` |
| `Fabushi/SourceFiles/boxes/share_box.cpp` | `TCG-N03` | `ShareBox` | `crates/fabushi_desktop/src/views/boxes/share_box.rs` | 2410 | `tests/test_tcg_n03_share_box.rs` |
| `Fabushi/SourceFiles/boxes/share_box.h` | `TCG-N03` | `ShareBox` | `crates/fabushi_desktop/src/views/boxes/share_box.rs` | 217 | `tests/test_tcg_n03_share_box.rs` |
| `Fabushi/SourceFiles/boxes/share_box.style` | `TCG-N03` | `ShareBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/share_box_style.rs` | 35 | `tests/test_tcg_n03_share_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_auction_box.cpp` | `TCG-N15` | `StarGiftAuctionBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_auction_box.rs` | 2122 | `tests/test_tcg_n15_star_gift_auction_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_auction_box.h` | `TCG-N15` | `StarGiftAuctionBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_auction_box.rs` | 82 | `tests/test_tcg_n15_star_gift_auction_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_box.cpp` | `TCG-N15` | `StarGiftBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_box.rs` | 5375 | `tests/test_tcg_n15_star_gift_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_box.h` | `TCG-N15` | `StarGiftBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_box.rs` | 233 | `tests/test_tcg_n15_star_gift_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_cover_box.cpp` | `TCG-N15` | `StarGiftCoverBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_cover_box.rs` | 1773 | `tests/test_tcg_n15_star_gift_cover_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_cover_box.h` | `TCG-N15` | `StarGiftCoverBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_cover_box.rs` | 146 | `tests/test_tcg_n15_star_gift_cover_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_craft_animation.cpp` | `TCG-N15` | `StarGiftCraftAnimation` | `crates/fabushi_desktop/src/views/boxes/star_gift_craft_animation.rs` | 1995 | `tests/test_tcg_n15_star_gift_craft_animation.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_craft_animation.h` | `TCG-N15` | `StarGiftCraftAnimation` | `crates/fabushi_desktop/src/views/boxes/star_gift_craft_animation.rs` | 223 | `tests/test_tcg_n15_star_gift_craft_animation.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_craft_box.cpp` | `TCG-N15` | `StarGiftCraftBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_craft_box.rs` | 1769 | `tests/test_tcg_n15_star_gift_craft_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_craft_box.h` | `TCG-N15` | `StarGiftCraftBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_craft_box.rs` | 50 | `tests/test_tcg_n15_star_gift_craft_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_preview_box.cpp` | `TCG-N15` | `StarGiftPreviewBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_preview_box.rs` | 1604 | `tests/test_tcg_n15_star_gift_preview_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_preview_box.h` | `TCG-N15` | `StarGiftPreviewBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_preview_box.rs` | 32 | `tests/test_tcg_n15_star_gift_preview_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_resale_box.cpp` | `TCG-N15` | `StarGiftResaleBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_resale_box.rs` | 841 | `tests/test_tcg_n15_star_gift_resale_box.rs` |
| `Fabushi/SourceFiles/boxes/star_gift_resale_box.h` | `TCG-N15` | `StarGiftResaleBox` | `crates/fabushi_desktop/src/views/boxes/star_gift_resale_box.rs` | 54 | `tests/test_tcg_n15_star_gift_resale_box.rs` |
| `Fabushi/SourceFiles/boxes/sticker_creator_box.cpp` | `TCG-N15` | `StickerCreatorBox` | `crates/fabushi_desktop/src/views/boxes/sticker_creator_box.rs` | 913 | `tests/test_tcg_n15_sticker_creator_box.rs` |
| `Fabushi/SourceFiles/boxes/sticker_creator_box.h` | `TCG-N15` | `StickerCreatorBox` | `crates/fabushi_desktop/src/views/boxes/sticker_creator_box.rs` | 47 | `tests/test_tcg_n15_sticker_creator_box.rs` |
| `Fabushi/SourceFiles/boxes/sticker_set_box.cpp` | `TCG-N15` | `StickerSetBox` | `crates/fabushi_desktop/src/views/boxes/sticker_set_box.rs` | 2915 | `tests/test_tcg_n15_sticker_set_box.rs` |
| `Fabushi/SourceFiles/boxes/sticker_set_box.h` | `TCG-N15` | `StickerSetBox` | `crates/fabushi_desktop/src/views/boxes/sticker_set_box.rs` | 94 | `tests/test_tcg_n15_sticker_set_box.rs` |
| `Fabushi/SourceFiles/boxes/stickers_box.cpp` | `TCG-N15` | `StickersBox` | `crates/fabushi_desktop/src/views/boxes/stickers_box.rs` | 2900 | `tests/test_tcg_n15_stickers_box.rs` |
| `Fabushi/SourceFiles/boxes/stickers_box.h` | `TCG-N15` | `StickersBox` | `crates/fabushi_desktop/src/views/boxes/stickers_box.rs` | 164 | `tests/test_tcg_n15_stickers_box.rs` |
| `Fabushi/SourceFiles/boxes/stickers_box.style` | `TCG-N15` | `StickersBoxStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/stickers_box_style.rs` | 24 | `tests/test_tcg_n15_stickers_box.rs` |
| `Fabushi/SourceFiles/boxes/transfer_gift_box.cpp` | `TCG-N15` | `TransferGiftBox` | `crates/fabushi_desktop/src/views/boxes/transfer_gift_box.rs` | 2090 | `tests/test_tcg_n15_transfer_gift_box.rs` |
| `Fabushi/SourceFiles/boxes/transfer_gift_box.h` | `TCG-N15` | `TransferGiftBox` | `crates/fabushi_desktop/src/views/boxes/transfer_gift_box.rs` | 97 | `tests/test_tcg_n15_transfer_gift_box.rs` |
| `Fabushi/SourceFiles/boxes/translate_box.cpp` | `TCG-N03` | `TranslateBox` | `crates/fabushi_desktop/src/views/boxes/translate_box.rs` | 606 | `tests/test_tcg_n03_translate_box.rs` |
| `Fabushi/SourceFiles/boxes/translate_box.h` | `TCG-N03` | `TranslateBox` | `crates/fabushi_desktop/src/views/boxes/translate_box.rs` | 46 | `tests/test_tcg_n03_translate_box.rs` |
| `Fabushi/SourceFiles/boxes/translate_box_content.cpp` | `TCG-N03` | `TranslateBoxContent` | `crates/fabushi_desktop/src/views/boxes/translate_box_content.rs` | 242 | `tests/test_tcg_n03_translate_box_content.rs` |
| `Fabushi/SourceFiles/boxes/translate_box_content.h` | `TCG-N03` | `TranslateBoxContent` | `crates/fabushi_desktop/src/views/boxes/translate_box_content.rs` | 66 | `tests/test_tcg_n03_translate_box_content.rs` |
| `Fabushi/SourceFiles/boxes/unconfirmed_auth_denied_box.cpp` | `TCG-N03` | `UnconfirmedAuthDeniedBox` | `crates/fabushi_desktop/src/views/boxes/unconfirmed_auth_denied_box.rs` | 166 | `tests/test_tcg_n03_unconfirmed_auth_denied_box.rs` |
| `Fabushi/SourceFiles/boxes/unconfirmed_auth_denied_box.h` | `TCG-N03` | `UnconfirmedAuthDeniedBox` | `crates/fabushi_desktop/src/views/boxes/unconfirmed_auth_denied_box.rs` | 21 | `tests/test_tcg_n03_unconfirmed_auth_denied_box.rs` |
| `Fabushi/SourceFiles/boxes/url_auth_box.cpp` | `TCG-N03` | `UrlAuthBox` | `crates/fabushi_desktop/src/views/boxes/url_auth_box.rs` | 945 | `tests/test_tcg_n03_url_auth_box.rs` |
| `Fabushi/SourceFiles/boxes/url_auth_box.h` | `TCG-N03` | `UrlAuthBox` | `crates/fabushi_desktop/src/views/boxes/url_auth_box.rs` | 36 | `tests/test_tcg_n03_url_auth_box.rs` |
| `Fabushi/SourceFiles/boxes/url_auth_box_content.cpp` | `TCG-N03` | `UrlAuthBoxContent` | `crates/fabushi_desktop/src/views/boxes/url_auth_box_content.rs` | 658 | `tests/test_tcg_n03_url_auth_box_content.rs` |
| `Fabushi/SourceFiles/boxes/url_auth_box_content.h` | `TCG-N03` | `UrlAuthBoxContent` | `crates/fabushi_desktop/src/views/boxes/url_auth_box_content.rs` | 105 | `tests/test_tcg_n03_url_auth_box_content.rs` |
| `Fabushi/SourceFiles/boxes/url_auth_box_content.style` | `TCG-N03` | `UrlAuthBoxContentStyleSheet` | `crates/fabushi_desktop/src/theme/boxes/url_auth_box_content_style.rs` | 54 | `tests/test_tcg_n03_url_auth_box_content.rs` |
| `Fabushi/SourceFiles/boxes/username_box.cpp` | `TCG-N03` | `UsernameBox` | `crates/fabushi_desktop/src/views/boxes/username_box.rs` | 448 | `tests/test_tcg_n03_username_box.rs` |
| `Fabushi/SourceFiles/boxes/username_box.h` | `TCG-N03` | `UsernameBox` | `crates/fabushi_desktop/src/views/boxes/username_box.rs` | 37 | `tests/test_tcg_n03_username_box.rs` |

## Deep Source Reading Evidence

### `Fabushi/SourceFiles/boxes/about_sponsored_box.h`
- **Classes & Structs**: GenericBox
- **Core Methods & Signals**: AboutSponsoredBox
- **Target**: `AboutSponsoredBox` in `crates/fabushi_desktop/src/views/boxes/about_sponsored_box.rs`

### `Fabushi/SourceFiles/boxes/abstract_box.h`
- **Classes & Structs**: Painter, RoundButton, IconButton, ScrollArea, FlatLabel, FadeShadow
- **Core Methods & Signals**: internal::showBox, showBox, show, hideLayer
- **Target**: `AbstractBox` in `crates/fabushi_desktop/src/views/boxes/abstract_box.rs`

### `Fabushi/SourceFiles/boxes/add_contact_box.cpp`
- **Classes & Structs**: TLUsers, Flag, TabbedRequest
- **Core Methods & Signals**: tr::link, tr::lng_box_done, Ui::MakeConfirmBox, tr::lng_cant_invite_make_admin, ranges::any_of, Ui::MakeInformBox
- **Target**: `AddContactBox` in `crates/fabushi_desktop/src/views/boxes/add_contact_box.rs`

### `Fabushi/SourceFiles/boxes/add_contact_box.h`
- **Classes & Structs**: PeerListBox, RequestPeerQuery, SessionNavigation, Session, FlatLabel, InputField, PhoneInput, UsernameInput, Checkbox, RadioenumGroup, Radioenum, LinkButton
- **Core Methods & Signals**: ShowAddParticipantsError, AddContactBox, prepare, paintEvent, resizeEvent, setInnerFocus
- **Target**: `AddContactBox` in `crates/fabushi_desktop/src/views/boxes/add_contact_box.rs`

### `Fabushi/SourceFiles/boxes/add_contact_box.style`
- **Core Methods & Signals**: point, margins, font, InputField
- **Style Tokens**: contactUserIcon: icon, contactPhoneIcon: icon, contactIconPosition: point, contactPadding: margins, contactSkip: 9px, contactPhoneSkip: 30px
- **Target**: `AddContactBoxStyleSheet` in `crates/fabushi_desktop/src/theme/boxes/add_contact_box_style.rs`

### `Fabushi/SourceFiles/boxes/auto_download_box.cpp`
- **Classes & Structs**: PeerBuckets, ExceptionsBoxController, Type, Source, Override, Pair
- **Core Methods & Signals**: ExceptionsBoxController::ExceptionsBoxController, ExceptionsBoxController::session, ExceptionsBoxController::rowClicked, ExceptionsBoxController::prepareViewHook, ExceptionsBoxController::createRow, ranges::max_element
- **Target**: `AutoDownloadBox` in `crates/fabushi_desktop/src/views/boxes/auto_download_box.rs`

### `Fabushi/SourceFiles/boxes/auto_download_box.h`
- **Classes & Structs**: Session, Source, AutoDownloadBox
- **Core Methods & Signals**: AutoDownloadBox, prepare, setupContent
- **Target**: `AutoDownloadBox` in `crates/fabushi_desktop/src/views/boxes/auto_download_box.rs`

### `Fabushi/SourceFiles/boxes/auto_lock_box.h`
- **Classes & Structs**: Radiobutton, AutoLockBox
- **Core Methods & Signals**: AutoLockBox, prepare, durationChanged
- **Target**: `AutoLockBox` in `crates/fabushi_desktop/src/views/boxes/auto_lock_box.rs`

### `Fabushi/SourceFiles/boxes/background_box.cpp`
- **Classes & Structs**: BackgroundBox, Paper, Selected, DeleteSelected, Selection, Update, Type
- **Core Methods & Signals**: style::DevicePixelRatio, BackgroundBox::BackgroundBox, BackgroundBox::prepare, tr::lng_backgrounds_header, tr::lng_close, Ui::AddSkip
- **Target**: `BackgroundBox` in `crates/fabushi_desktop/src/views/boxes/background_box.rs`

### `Fabushi/SourceFiles/boxes/background_box.h`
- **Classes & Structs**: PeerData, SessionController, WallPaper, BackgroundBox, Inner
- **Core Methods & Signals**: BackgroundBox, prepare, chosen, removePaper, resetForPeer, chooseFromFile
- **Target**: `BackgroundBox` in `crates/fabushi_desktop/src/views/boxes/background_box.rs`

