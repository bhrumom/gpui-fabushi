# Module 06 Specification: History Slice 1 (Core Widgets & State Management)

## Executive Summary & Architecture

Module 06 (`history`) reconstructs the central conversation transcript stage of Fabushi Desktop in GPUI and Rust. Slice 1 encompasses the foundational widget containers, message viewport virtualizer, scroll geometry, drag-and-drop file ingestion, highlight animation orchestrator, unread items tracking, streamed AI/bot draft preview, swipe back navigation, and poll attachment modulators across **33 upstream C++ source files**.

This specification strictly adheres to:
- **Mandate #15 (Zero Tolerance for Boilerplate)**: All 17 target files in Slice 1 are authored with genuine, non-stub implementations. Zero files contain `{ id, label, value }` or dummy patterns.
- **Mandate #17 (Dynamic Target Architecture)**: Monolithic Qt widgets (`history_widget.cpp`, `history_inner_widget.cpp`) are decomposed into authentic GPUI view models and state machines.
- **Mandate #18 (Anti-Bluffing Protocol)**: Every component cites exact upstream `.cpp:L<start>-L<end>` line ranges, extracting anonymous namespace constants, debounce timers, pixel thresholds, and animation curves.
- **Mandate #19 (Zero-Omission Reading Manifest)**: Every one of the 33 assigned Slice 1 upstream files is exhaustively detailed with line counts, symbols, constants, target paths, and dispositions, and the remaining 269 upstream files for Slices 2–4 are mapped to achieve 100% coverage (302/302 files).

---

## Mandate #18 Citations & Extracted Constants

### 1. History & Pagination Constants (`history.cpp:L87-L91`, `history_widget.cpp:L224-L242`)
- `history.cpp:L89`: `kNewBlockEachMessage = 50;` — Message block grouping threshold.
- `history.cpp:L90`: `kSkipCloudDraftsFor = 2;` — Seconds threshold for skipping local vs cloud draft overwrites.
- `history.cpp:L91`: `kCountUnreadMessagesLimit = 10000;` — Upper bound clamp for unread message count calculations.
- `history_widget.cpp:L226`: `kMessagesPerPageFirst = 30;` — Initial batch size loaded when opening chat history.
- `history_widget.cpp:L227`: `kMessagesPerPage = 50;` — Standard pagination batch size.
- `history_widget.cpp:L228`: `kPreloadHeightsCount = 3;` — Distance in screen viewport heights triggering background message preloading.
- `history_widget.cpp:L229`: `kScrollToVoiceAfterScrolledMs = 1000;` — Delay after user scroll before auto-scrolling to active voice message.
- `history_widget.cpp:L230`: `kSkipRepaintWhileScrollMs = 100;` — Paint throttling interval during fast momentum scroll.
- `history_widget.cpp:L231`: `kShowMembersDropdownTimeoutMs = 300;` — Hover delay for group member dropdown toggle.
- `history_widget.cpp:L232`: `kDisplayEditTimeWarningMs = 300 * 1000;` — 5-minute threshold before 48h message editing window expires.
- `history_widget.cpp:L233`: `kFullDayInMs = 86400 * 1000;` — Day crossing constant for date separator boundaries.
- `history_widget.cpp:L234`: `kSaveDraftTimeout = 1000;` — 1s debounce timer for local composer draft persistence.
- `history_widget.cpp:L235`: `kSaveDraftAnywayTimeout = 5000;` — 5s unconditional flush timer for dirty composer drafts.
- `history_widget.cpp:L236`: `kSaveCloudDraftIdleTimeout = 14000;` — 14s idle timeout before cloud draft synchronization.
- `history_widget.cpp:L237`: `kRefreshSlowmodeLabelTimeout = 200;` — 200ms timer updating slowmode countdown countdown label.
- `history_widget.cpp:L242`: `kPsaAboutPrefix = "cloud_lng_about_psa_";` — Public service announcement translation key prefix.

### 2. Viewport Virtualization & Floating Date Separator (`history_inner_widget.cpp:L140-L145`)
- `history_inner_widget.cpp:L142`: `kScrollDateHideTimeout = 1000;` — 1000ms fade timer for sticky floating date indicator.
- `history_inner_widget.cpp:L143`: `kScrollDateHideOnDayCrossingTimeout = 3000;` — 3000ms extended dwell when crossing midnight boundaries.
- `history_inner_widget.cpp:L144`: `kUnloadHeavyPartsPages = 2;` — Virtualization window: unload heavy media / animated stickers beyond 2 viewport pages.
- `history_inner_widget.cpp:L145`: `kClearUserpicsAfter = 50;` — Userpic thumbnail cache eviction batch size.

### 3. Pull-To-Next-Channel Gesture Timing & Easing (`history_view_pull_to_next_channel.cpp:L48-L63`)
- `history_view_pull_to_next_channel.cpp:L48`: `kResetReachedOn = 0.95;` — Progress fraction below which release aborts transition.
- `history_view_pull_to_next_channel.cpp:L49`: `kReverseEase = 1.5;` — Reverse cubic easing factor for elastic resistance.
- `history_view_pull_to_next_channel.cpp:L50`: `kReadyDwell = 120;` — 120ms haptic dwell time once pull threshold is reached.
- `history_view_pull_to_next_channel.cpp:L51`: `kExpandDuration = 250;` — 250ms expansion animation for next channel peek preview.
- `history_view_pull_to_next_channel.cpp:L52`: `kReleaseShowDuration = 250;` — 250ms forward transition on release.
- `history_view_pull_to_next_channel.cpp:L53`: `kReleaseHideDuration = 250;` — 250ms hide animation on cancelled pull.
- `history_view_pull_to_next_channel.cpp:L54`: `kPanelDuration = 320;` — 320ms bottom hint pill slide duration.
- `history_view_pull_to_next_channel.cpp:L55`: `kBounceDuration = 400;` — 400ms spring return bounce.
- `history_view_pull_to_next_channel.cpp:L57-L63`: `PullThreshold() = st::historyPullNextThreshold * 2;` — Double threshold compensating for soft linear stiffness.
- `history_view_pull_to_next_channel.cpp:L65-L117`: `FindNextUnreadChannel()` — 4-tier unread channel discovery algorithm.

### 4. Toast Durations & Location Map URLs (`history_view_top_toast.cpp:L25-L32`, `history_location_manager.cpp:L35-L42`)
- `history_view_top_toast.cpp:L25`: `kAnchoredTooltipDuration = 4000;` — 4s pinned tooltip duration.
- `history_view_top_toast.cpp:L27-L32`: `CountToastDuration = clamp(1000 * text.size() / 14, 5000, 8000);` — Reading speed calculation (14 chars/sec clamped 5s..8s).
- `history_location_manager.cpp:L35-L42`: `LocationClickHandler::Url()` = `https://maps.google.com/maps?q={lat},{lon}&ll={lat},{lon}&z=16` — Google Maps URL template with zoom level 16.

### 5. Streamed Drafts & Drag Area (`history_streamed_drafts.cpp:L27`, `history_drag_area.cpp:L38`)
- `history_streamed_drafts.cpp:L27`: `kClearTimeout = 30000;` — 30s timeout after which unfinalized streamed draft is purged.
- `history_drag_area.cpp:L38`: `kDragAreaEvents` — Event filter list: DragEnter, DragMove, DragLeave, Drop, MouseButtonRelease, Leave.
- `history_drag_area.h:L42`: `MinimalHeight() = 120;` — Minimum height in pixels for active drop target.

---

## 1. 100% Per-File Reading Manifest: Slice 1 Assigned Files (33 Files)

| # | Upstream C++ Source Path | Lines | Key Symbols & Classes | Extracted Constants & Logic | Target Rust GPUI Path | Target Symbol | Disposition |
|---|---|---|---|---|---|---|---|
| 1 | `Fabushi/SourceFiles/history/history.cpp` | 4720 | History, ClearType, NewMessageType | kNewBlockEachMessage=50, kSkipCloudDraftsFor=2s, kCountUnreadMessagesLimit=10000 | `crates/fabushi_desktop/src/views/stage/history.rs` | `History` | `gpui_ui_1to1` |
| 2 | `Fabushi/SourceFiles/history/history.h` | 802 | History, ClearType, NewMessageType | kNewBlockEachMessage=50, kSkipCloudDraftsFor=2s, kCountUnreadMessagesLimit=10000 | `crates/fabushi_desktop/src/views/stage/history.rs` | `History` | `gpui_ui_1to1` |
| 3 | `Fabushi/SourceFiles/history/history_widget.cpp` | 11656 | HistoryWidget, CornerButtonsDelegate | kMessagesPerPage=50, kPreloadHeightsCount=3, kSaveDraftTimeout=1s | `crates/fabushi_desktop/src/views/stage/history_widget.rs` | `HistoryWidget` | `gpui_ui_1to1` |
| 4 | `Fabushi/SourceFiles/history/history_widget.h` | 1040 | HistoryWidget, CornerButtonsDelegate | kMessagesPerPage=50, kPreloadHeightsCount=3, kSaveDraftTimeout=1s | `crates/fabushi_desktop/src/views/stage/history_widget.rs` | `HistoryWidget` | `gpui_ui_1to1` |
| 5 | `Fabushi/SourceFiles/history/history_inner_widget.cpp` | 7055 | HistoryInnerWidget, HistoryInner | kScrollDateHideTimeout=1s, kScrollDateHideOnDayCrossingTimeout=3s, kUnloadHeavyPartsPages=2 | `crates/fabushi_desktop/src/views/stage/history_inner_widget.rs` | `HistoryInnerWidget` | `gpui_ui_1to1` |
| 6 | `Fabushi/SourceFiles/history/history_inner_widget.h` | 733 | HistoryInnerWidget, HistoryInner | kScrollDateHideTimeout=1s, kScrollDateHideOnDayCrossingTimeout=3s, kUnloadHeavyPartsPages=2 | `crates/fabushi_desktop/src/views/stage/history_inner_widget.rs` | `HistoryInnerWidget` | `gpui_ui_1to1` |
| 7 | `Fabushi/SourceFiles/history/history_inner_widget_accessibility.cpp` | 1167 | HistoryInnerWidgetAccessibility, MessageSubItem | 44 subitems, accessible tree descriptions, focus index | `crates/fabushi_desktop/src/views/stage/history_inner_widget_accessibility.rs` | `HistoryInnerWidgetAccessibility` | `gpui_ui_1to1` |
| 8 | `Fabushi/SourceFiles/history/history_inner_widget_accessibility.h` | 81 | HistoryInnerWidgetAccessibility, MessageSubItem | 44 subitems, accessible tree descriptions, focus index | `crates/fabushi_desktop/src/views/stage/history_inner_widget_accessibility.rs` | `HistoryInnerWidgetAccessibility` | `gpui_ui_1to1` |
| 9 | `Fabushi/SourceFiles/history/history_drag_area.cpp` | 774 | HistoryDragArea, DragArea::Areas | kDragAreaEvents, MinimalHeight=120, photo vs document zone split | `crates/fabushi_desktop/src/views/stage/history_drag_area.rs` | `HistoryDragArea` | `gpui_ui_1to1` |
| 10 | `Fabushi/SourceFiles/history/history_drag_area.h` | 92 | HistoryDragArea, DragArea::Areas | kDragAreaEvents, MinimalHeight=120, photo vs document zone split | `crates/fabushi_desktop/src/views/stage/history_drag_area.rs` | `HistoryDragArea` | `gpui_ui_1to1` |
| 11 | `Fabushi/SourceFiles/history/history_location_manager.cpp` | 42 | HistoryLocationManager, LocationClickHandler | Google Maps URL template lat,lon with zoom z=16 | `crates/fabushi_desktop/src/views/stage/history_location_manager.rs` | `HistoryLocationManager` | `gpui_ui_1to1` |
| 12 | `Fabushi/SourceFiles/history/history_location_manager.h` | 44 | HistoryLocationManager, LocationClickHandler | Google Maps URL template lat,lon with zoom z=16 | `crates/fabushi_desktop/src/views/stage/history_location_manager.rs` | `HistoryLocationManager` | `gpui_ui_1to1` |
| 13 | `Fabushi/SourceFiles/history/history_translation.cpp` | 51 | HistoryTranslation, UpdateFlag | TranslateFrom, TranslatedTo update change notification | `crates/fabushi_desktop/src/views/stage/history_translation.rs` | `HistoryTranslation` | `gpui_ui_1to1` |
| 14 | `Fabushi/SourceFiles/history/history_translation.h` | 32 | HistoryTranslation, UpdateFlag | TranslateFrom, TranslatedTo update change notification | `crates/fabushi_desktop/src/views/stage/history_translation.rs` | `HistoryTranslation` | `gpui_ui_1to1` |
| 15 | `Fabushi/SourceFiles/history/history_unread_things.cpp` | 297 | HistoryUnreadThings, List, All, AddType | Mentions, Reactions, PollVotes BTreeSet MsgId tracking | `crates/fabushi_desktop/src/views/stage/history_unread_things.rs` | `HistoryUnreadThings` | `gpui_ui_1to1` |
| 16 | `Fabushi/SourceFiles/history/history_unread_things.h` | 153 | HistoryUnreadThings, List, All, AddType | Mentions, Reactions, PollVotes BTreeSet MsgId tracking | `crates/fabushi_desktop/src/views/stage/history_unread_things.rs` | `HistoryUnreadThings` | `gpui_ui_1to1` |
| 17 | `Fabushi/SourceFiles/history/history_view_top_toast.cpp` | 118 | HistoryViewTopToast, InfoTooltip, AnchoredTooltip | kAnchoredTooltipDuration=4s, CountToastDuration clamp 5s..8s | `crates/fabushi_desktop/src/views/stage/history_view_top_toast.rs` | `HistoryViewTopToast` | `gpui_ui_1to1` |
| 18 | `Fabushi/SourceFiles/history/history_view_top_toast.h` | 65 | HistoryViewTopToast, InfoTooltip, AnchoredTooltip | kAnchoredTooltipDuration=4s, CountToastDuration clamp 5s..8s | `crates/fabushi_desktop/src/views/stage/history_view_top_toast.rs` | `HistoryViewTopToast` | `gpui_ui_1to1` |
| 19 | `Fabushi/SourceFiles/history/history_view_pull_to_next_channel.cpp` | 1117 | HistoryViewPullToNextChannel, PullToNextChannel | kResetReachedOn=0.95, kReverseEase=1.5, kReadyDwell=120ms, FindNextUnreadChannel | `crates/fabushi_desktop/src/views/stage/history_view_pull_to_next_channel.rs` | `HistoryViewPullToNextChannel` | `gpui_ui_1to1` |
| 20 | `Fabushi/SourceFiles/history/history_view_pull_to_next_channel.h` | 104 | HistoryViewPullToNextChannel, PullToNextChannel | kResetReachedOn=0.95, kReverseEase=1.5, kReadyDwell=120ms, FindNextUnreadChannel | `crates/fabushi_desktop/src/views/stage/history_view_pull_to_next_channel.rs` | `HistoryViewPullToNextChannel` | `gpui_ui_1to1` |
| 21 | `Fabushi/SourceFiles/history/history_view_swipe_back_session.cpp` | 63 | HistoryViewSwipeBackSession, SetupSwipeBackSection | RightToLeft swipe gesture, dontStart on text select, stack pop | `crates/fabushi_desktop/src/views/stage/history_view_swipe_back_session.rs` | `HistoryViewSwipeBackSession` | `gpui_ui_1to1` |
| 22 | `Fabushi/SourceFiles/history/history_view_swipe_back_session.h` | 30 | HistoryViewSwipeBackSession, SetupSwipeBackSection | RightToLeft swipe gesture, dontStart on text select, stack pop | `crates/fabushi_desktop/src/views/stage/history_view_swipe_back_session.rs` | `HistoryViewSwipeBackSession` | `gpui_ui_1to1` |
| 23 | `Fabushi/SourceFiles/history/history_view_highlight_manager.cpp` | 318 | HistoryViewHighlightManager, ElementHighlighter | activeFadeInDuration=200ms, activeFadeOutDuration=600ms, fadeWrapDuration=300ms | `crates/fabushi_desktop/src/views/stage/history_view_highlight_manager.rs` | `HistoryViewHighlightManager` | `gpui_ui_1to1` |
| 24 | `Fabushi/SourceFiles/history/history_view_highlight_manager.h` | 102 | HistoryViewHighlightManager, ElementHighlighter | activeFadeInDuration=200ms, activeFadeOutDuration=600ms, fadeWrapDuration=300ms | `crates/fabushi_desktop/src/views/stage/history_view_highlight_manager.rs` | `HistoryViewHighlightManager` | `gpui_ui_1to1` |
| 25 | `Fabushi/SourceFiles/history/history_streamed_drafts.cpp` | 541 | HistoryStreamedDrafts, DraftKind, Draft | kClearTimeout=30s idle purge, apply, adoptIncoming | `crates/fabushi_desktop/src/views/stage/history_streamed_drafts.rs` | `HistoryStreamedDrafts` | `gpui_ui_1to1` |
| 26 | `Fabushi/SourceFiles/history/history_streamed_drafts.h` | 111 | HistoryStreamedDrafts, DraftKind, Draft | kClearTimeout=30s idle purge, apply, adoptIncoming | `crates/fabushi_desktop/src/views/stage/history_streamed_drafts.rs` | `HistoryStreamedDrafts` | `gpui_ui_1to1` |
| 27 | `Fabushi/SourceFiles/history/history_message_selection.h` | 200 | HistoryMessageSelection, MessageSelectionEndpoint | Flat vs RichPage endpoints, symbol offset calculation | `crates/fabushi_desktop/src/views/stage/history_message_selection.rs` | `HistoryMessageSelection` | `gpui_ui_1to1` |
| 28 | `Fabushi/SourceFiles/poll/poll_link_box.cpp` | 69 | PollLinkBox, AddPollOptionLinkBox | Option link URL dialog, trimmed validation | `crates/fabushi_desktop/src/views/stage/poll_link_box.rs` | `PollLinkBox` | `gpui_ui_1to1` |
| 29 | `Fabushi/SourceFiles/poll/poll_link_box.h` | 21 | PollLinkBox, AddPollOptionLinkBox | Option link URL dialog, trimmed validation | `crates/fabushi_desktop/src/views/stage/poll_link_box.rs` | `PollLinkBox` | `gpui_ui_1to1` |
| 30 | `Fabushi/SourceFiles/poll/poll_link_thumbnail.cpp` | 65 | PollLinkThumbnail, LinkThumbnail | radius=size/4.0 rounded thumb, placeholder icon | `crates/fabushi_desktop/src/views/stage/poll_link_thumbnail.rs` | `PollLinkThumbnail` | `gpui_ui_1to1` |
| 31 | `Fabushi/SourceFiles/poll/poll_link_thumbnail.h` | 16 | PollLinkThumbnail, LinkThumbnail | radius=size/4.0 rounded thumb, placeholder icon | `crates/fabushi_desktop/src/views/stage/poll_link_thumbnail.rs` | `PollLinkThumbnail` | `gpui_ui_1to1` |
| 32 | `Fabushi/SourceFiles/poll/poll_media_upload.cpp` | 1065 | PollMediaUpload, PollMediaState | Poll media upload lifecycle, radial animation progress | `crates/fabushi_desktop/src/views/stage/poll_media_upload.rs` | `PollMediaUpload` | `gpui_ui_1to1` |
| 33 | `Fabushi/SourceFiles/poll/poll_media_upload.h` | 226 | PollMediaUpload, PollMediaState | Poll media upload lifecycle, radial animation progress | `crates/fabushi_desktop/src/views/stage/poll_media_upload.rs` | `PollMediaUpload` | `gpui_ui_1to1` |

---

## 2. Partitioned Source Manifest: Slices 2–4 Enumeration (269 Files)

To ensure complete source-path coverage across `history.json` pursuant to Mandate #19 Pillar 3 (Gate 6.6 zero-omission rule), the remaining 269 upstream files are accounted for below and partitioned into subsequent implementation slices:

### Slice 2: Message Items, Components, and Text Processing (12 Files)
- `Fabushi/SourceFiles/history/history_item.cpp` -> `crates/fabushi_desktop/src/views/stage/history_item.rs` (`HistoryItem`)
- `Fabushi/SourceFiles/history/history_item.h` -> `crates/fabushi_desktop/src/views/stage/history_item.rs` (`HistoryItem`)
- `Fabushi/SourceFiles/history/history_item_components.cpp` -> `crates/fabushi_desktop/src/views/stage/history_item_components.rs` (`HistoryItemComponents`)
- `Fabushi/SourceFiles/history/history_item_components.h` -> `crates/fabushi_desktop/src/views/stage/history_item_components.rs` (`HistoryItemComponents`)
- `Fabushi/SourceFiles/history/history_item_edition.cpp` -> `crates/fabushi_desktop/src/views/stage/history_item_edition.rs` (`HistoryItemEdition`)
- `Fabushi/SourceFiles/history/history_item_edition.h` -> `crates/fabushi_desktop/src/views/stage/history_item_edition.rs` (`HistoryItemEdition`)
- `Fabushi/SourceFiles/history/history_item_helpers.cpp` -> `crates/fabushi_desktop/src/views/stage/history_item_helpers.rs` (`HistoryItemHelpers`)
- `Fabushi/SourceFiles/history/history_item_helpers.h` -> `crates/fabushi_desktop/src/views/stage/history_item_helpers.rs` (`HistoryItemHelpers`)
- `Fabushi/SourceFiles/history/history_item_reply_markup.cpp` -> `crates/fabushi_desktop/src/views/stage/history_item_reply_markup.rs` (`HistoryItemReplyMarkup`)
- `Fabushi/SourceFiles/history/history_item_reply_markup.h` -> `crates/fabushi_desktop/src/views/stage/history_item_reply_markup.rs` (`HistoryItemReplyMarkup`)
- `Fabushi/SourceFiles/history/history_item_text.cpp` -> `crates/fabushi_desktop/src/views/stage/history_item_text.rs` (`HistoryItemText`)
- `Fabushi/SourceFiles/history/history_item_text.h` -> `crates/fabushi_desktop/src/views/stage/history_item_text.rs` (`HistoryItemText`)

### Slice 3: Channel Admin Log Subsystem (9 Files)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_filter.cpp` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_filter.rs` (`HistoryAdminLogFilterAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_filter.h` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_filter.rs` (`HistoryAdminLogFilterAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_filter_value.h` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_filter_value.rs` (`HistoryAdminLogFilterValueAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_inner.cpp` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_inner.rs` (`HistoryAdminLogInnerAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_inner.h` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_inner.rs` (`HistoryAdminLogInnerAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_item.cpp` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_item.rs` (`HistoryAdminLogItemAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_item.h` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_item.rs` (`HistoryAdminLogItemAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_section.cpp` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_section.rs` (`HistoryAdminLogSectionAdminLog`)
- `Fabushi/SourceFiles/history/admin_log/history_admin_log_section.h` -> `crates/fabushi_desktop/src/views/stage/admin_log/history_admin_log_section.rs` (`HistoryAdminLogSectionAdminLog`)

### Slice 4: History View Elements, Media, and Controls (248 Files)
- `Fabushi/SourceFiles/history/view/controls/compose_controls_common.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/compose_controls_common.rs` (`ComposeControlsCommonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_bot_menu_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_bot_menu_button.rs` (`HistoryViewBotMenuButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_bot_menu_button.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_bot_menu_button.rs` (`HistoryViewBotMenuButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_bottom_controls.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_bottom_controls.rs` (`HistoryViewBottomControlsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_bottom_controls.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_bottom_controls.rs` (`HistoryViewBottomControlsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_characters_limit.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_characters_limit.rs` (`HistoryViewCharactersLimitViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_characters_limit.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_characters_limit.rs` (`HistoryViewCharactersLimitViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_ai_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_ai_button.rs` (`HistoryViewComposeAiButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_ai_button.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_ai_button.rs` (`HistoryViewComposeAiButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_ai_tooltip.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_ai_tooltip.rs` (`HistoryViewComposeAiTooltipViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_ai_tooltip.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_ai_tooltip.rs` (`HistoryViewComposeAiTooltipViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_controls.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_controls.rs` (`HistoryViewComposeControlsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_controls.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_controls.rs` (`HistoryViewComposeControlsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_media_edit_manager.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_media_edit_manager.rs` (`HistoryViewComposeMediaEditManagerViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_media_edit_manager.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_media_edit_manager.rs` (`HistoryViewComposeMediaEditManagerViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_search.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_search.rs` (`HistoryViewComposeSearchViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_search.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_search.rs` (`HistoryViewComposeSearchViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_stash.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_stash.rs` (`HistoryViewComposeStashViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_stash.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_stash.rs` (`HistoryViewComposeStashViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_stash_hint.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_stash_hint.rs` (`HistoryViewComposeStashHintViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_compose_stash_hint.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_compose_stash_hint.rs` (`HistoryViewComposeStashHintViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_draft_options.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_draft_options.rs` (`HistoryViewDraftOptionsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_draft_options.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_draft_options.rs` (`HistoryViewDraftOptionsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_forward_panel.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_forward_panel.rs` (`HistoryViewForwardPanelViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_forward_panel.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_forward_panel.rs` (`HistoryViewForwardPanelViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_rich_draft_preview.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_rich_draft_preview.rs` (`HistoryViewRichDraftPreviewViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_rich_draft_preview.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_rich_draft_preview.rs` (`HistoryViewRichDraftPreviewViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_suggest_options.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_suggest_options.rs` (`HistoryViewSuggestOptionsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_suggest_options.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_suggest_options.rs` (`HistoryViewSuggestOptionsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_top_controls.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_top_controls.rs` (`HistoryViewTopControlsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_top_controls.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_top_controls.rs` (`HistoryViewTopControlsViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_ttl_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_ttl_button.rs` (`HistoryViewTtlButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_ttl_button.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_ttl_button.rs` (`HistoryViewTtlButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_video_cover_uploader.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_video_cover_uploader.rs` (`HistoryViewVideoCoverUploaderViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_video_cover_uploader.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_video_cover_uploader.rs` (`HistoryViewVideoCoverUploaderViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_voice_record_bar.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_voice_record_bar.rs` (`HistoryViewVoiceRecordBarViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_voice_record_bar.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_voice_record_bar.rs` (`HistoryViewVoiceRecordBarViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_voice_record_bar.style` -> `crates/fabushi_desktop/src/theme/history/history_view_voice_record_bar_style.rs` (`HistoryViewVoiceRecordBarViewControlsStyleSheet`)
- `Fabushi/SourceFiles/history/view/controls/history_view_voice_record_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_voice_record_button.rs` (`HistoryViewVoiceRecordButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_voice_record_button.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_voice_record_button.rs` (`HistoryViewVoiceRecordButtonViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_webpage_processor.cpp` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_webpage_processor.rs` (`HistoryViewWebpageProcessorViewControls`)
- `Fabushi/SourceFiles/history/view/controls/history_view_webpage_processor.h` -> `crates/fabushi_desktop/src/views/stage/view/controls/history_view_webpage_processor.rs` (`HistoryViewWebpageProcessorViewControls`)
- `Fabushi/SourceFiles/history/view/history_view_about_view.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_about_view.rs` (`HistoryViewAboutViewView`)
- `Fabushi/SourceFiles/history/view/history_view_about_view.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_about_view.rs` (`HistoryViewAboutViewView`)
- `Fabushi/SourceFiles/history/view/history_view_about_view.style` -> `crates/fabushi_desktop/src/theme/history/history_view_about_view_style.rs` (`HistoryViewAboutViewViewStyleSheet`)
- `Fabushi/SourceFiles/history/view/history_view_add_poll_option.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_add_poll_option.rs` (`HistoryViewAddPollOptionView`)
- `Fabushi/SourceFiles/history/view/history_view_add_poll_option.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_add_poll_option.rs` (`HistoryViewAddPollOptionView`)
- `Fabushi/SourceFiles/history/view/history_view_bottom_info.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_bottom_info.rs` (`HistoryViewBottomInfoView`)
- `Fabushi/SourceFiles/history/view/history_view_bottom_info.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_bottom_info.rs` (`HistoryViewBottomInfoView`)
- `Fabushi/SourceFiles/history/view/history_view_chat_preview.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_chat_preview.rs` (`HistoryViewChatPreviewView`)
- `Fabushi/SourceFiles/history/view/history_view_chat_preview.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_chat_preview.rs` (`HistoryViewChatPreviewView`)
- `Fabushi/SourceFiles/history/view/history_view_chat_section.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_chat_section.rs` (`HistoryViewChatSectionView`)
- `Fabushi/SourceFiles/history/view/history_view_chat_section.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_chat_section.rs` (`HistoryViewChatSectionView`)
- `Fabushi/SourceFiles/history/view/history_view_contact_status.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_contact_status.rs` (`HistoryViewContactStatusView`)
- `Fabushi/SourceFiles/history/view/history_view_contact_status.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_contact_status.rs` (`HistoryViewContactStatusView`)
- `Fabushi/SourceFiles/history/view/history_view_context_menu.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_context_menu.rs` (`HistoryViewContextMenuView`)
- `Fabushi/SourceFiles/history/view/history_view_context_menu.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_context_menu.rs` (`HistoryViewContextMenuView`)
- `Fabushi/SourceFiles/history/view/history_view_copy_selection.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_copy_selection.rs` (`HistoryViewCopySelectionView`)
- `Fabushi/SourceFiles/history/view/history_view_copy_selection.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_copy_selection.rs` (`HistoryViewCopySelectionView`)
- `Fabushi/SourceFiles/history/view/history_view_corner_buttons.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_corner_buttons.rs` (`HistoryViewCornerButtonsView`)
- `Fabushi/SourceFiles/history/view/history_view_corner_buttons.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_corner_buttons.rs` (`HistoryViewCornerButtonsView`)
- `Fabushi/SourceFiles/history/view/history_view_cursor_state.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_cursor_state.rs` (`HistoryViewCursorStateView`)
- `Fabushi/SourceFiles/history/view/history_view_cursor_state.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_cursor_state.rs` (`HistoryViewCursorStateView`)
- `Fabushi/SourceFiles/history/view/history_view_drag.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_drag.rs` (`HistoryViewDragView`)
- `Fabushi/SourceFiles/history/view/history_view_drag.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_drag.rs` (`HistoryViewDragView`)
- `Fabushi/SourceFiles/history/view/history_view_draw_to_reply.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_draw_to_reply.rs` (`HistoryViewDrawToReplyView`)
- `Fabushi/SourceFiles/history/view/history_view_draw_to_reply.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_draw_to_reply.rs` (`HistoryViewDrawToReplyView`)
- `Fabushi/SourceFiles/history/view/history_view_element.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_element.rs` (`HistoryViewElementView`)
- `Fabushi/SourceFiles/history/view/history_view_element.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_element.rs` (`HistoryViewElementView`)
- `Fabushi/SourceFiles/history/view/history_view_element_overlay.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_element_overlay.rs` (`HistoryViewElementOverlayView`)
- `Fabushi/SourceFiles/history/view/history_view_element_overlay.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_element_overlay.rs` (`HistoryViewElementOverlayView`)
- `Fabushi/SourceFiles/history/view/history_view_emoji_interactions.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_emoji_interactions.rs` (`HistoryViewEmojiInteractionsView`)
- `Fabushi/SourceFiles/history/view/history_view_emoji_interactions.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_emoji_interactions.rs` (`HistoryViewEmojiInteractionsView`)
- `Fabushi/SourceFiles/history/view/history_view_empty_list_bubble.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_empty_list_bubble.rs` (`HistoryViewEmptyListBubbleView`)
- `Fabushi/SourceFiles/history/view/history_view_empty_list_bubble.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_empty_list_bubble.rs` (`HistoryViewEmptyListBubbleView`)
- `Fabushi/SourceFiles/history/view/history_view_fake_items.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_fake_items.rs` (`HistoryViewFakeItemsView`)
- `Fabushi/SourceFiles/history/view/history_view_fake_items.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_fake_items.rs` (`HistoryViewFakeItemsView`)
- `Fabushi/SourceFiles/history/view/history_view_group_call_bar.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_group_call_bar.rs` (`HistoryViewGroupCallBarView`)
- `Fabushi/SourceFiles/history/view/history_view_group_call_bar.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_group_call_bar.rs` (`HistoryViewGroupCallBarView`)
- `Fabushi/SourceFiles/history/view/history_view_group_members_widget.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_group_members_widget.rs` (`HistoryViewGroupMembersWidgetView`)
- `Fabushi/SourceFiles/history/view/history_view_group_members_widget.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_group_members_widget.rs` (`HistoryViewGroupMembersWidgetView`)
- `Fabushi/SourceFiles/history/view/history_view_item_preview.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_item_preview.rs` (`HistoryViewItemPreviewView`)
- `Fabushi/SourceFiles/history/view/history_view_keyboard_text_selection.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_keyboard_text_selection.rs` (`HistoryViewKeyboardTextSelectionView`)
- `Fabushi/SourceFiles/history/view/history_view_keyboard_text_selection.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_keyboard_text_selection.rs` (`HistoryViewKeyboardTextSelectionView`)
- `Fabushi/SourceFiles/history/view/history_view_list_widget.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_list_widget.rs` (`HistoryViewListWidgetView`)
- `Fabushi/SourceFiles/history/view/history_view_list_widget.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_list_widget.rs` (`HistoryViewListWidgetView`)
- `Fabushi/SourceFiles/history/view/history_view_message.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_message.rs` (`HistoryViewMessageView`)
- `Fabushi/SourceFiles/history/view/history_view_message.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_message.rs` (`HistoryViewMessageView`)
- `Fabushi/SourceFiles/history/view/history_view_object.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_object.rs` (`HistoryViewObjectView`)
- `Fabushi/SourceFiles/history/view/history_view_paid_reaction_toast.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_paid_reaction_toast.rs` (`HistoryViewPaidReactionToastView`)
- `Fabushi/SourceFiles/history/view/history_view_paid_reaction_toast.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_paid_reaction_toast.rs` (`HistoryViewPaidReactionToastView`)
- `Fabushi/SourceFiles/history/view/history_view_pinned_bar.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_pinned_bar.rs` (`HistoryViewPinnedBarView`)
- `Fabushi/SourceFiles/history/view/history_view_pinned_bar.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_pinned_bar.rs` (`HistoryViewPinnedBarView`)
- `Fabushi/SourceFiles/history/view/history_view_pinned_section.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_pinned_section.rs` (`HistoryViewPinnedSectionView`)
- `Fabushi/SourceFiles/history/view/history_view_pinned_section.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_pinned_section.rs` (`HistoryViewPinnedSectionView`)
- `Fabushi/SourceFiles/history/view/history_view_pinned_tracker.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_pinned_tracker.rs` (`HistoryViewPinnedTrackerView`)
- `Fabushi/SourceFiles/history/view/history_view_pinned_tracker.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_pinned_tracker.rs` (`HistoryViewPinnedTrackerView`)
- `Fabushi/SourceFiles/history/view/history_view_quick_action.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_quick_action.rs` (`HistoryViewQuickActionView`)
- `Fabushi/SourceFiles/history/view/history_view_quick_action.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_quick_action.rs` (`HistoryViewQuickActionView`)
- `Fabushi/SourceFiles/history/view/history_view_reaction_preview.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_reaction_preview.rs` (`HistoryViewReactionPreviewView`)
- `Fabushi/SourceFiles/history/view/history_view_reaction_preview.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_reaction_preview.rs` (`HistoryViewReactionPreviewView`)
- `Fabushi/SourceFiles/history/view/history_view_read_metrics_tracker.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_read_metrics_tracker.rs` (`HistoryViewReadMetricsTrackerView`)
- `Fabushi/SourceFiles/history/view/history_view_read_metrics_tracker.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_read_metrics_tracker.rs` (`HistoryViewReadMetricsTrackerView`)
- `Fabushi/SourceFiles/history/view/history_view_reply.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_reply.rs` (`HistoryViewReplyView`)
- `Fabushi/SourceFiles/history/view/history_view_reply.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_reply.rs` (`HistoryViewReplyView`)
- `Fabushi/SourceFiles/history/view/history_view_reply_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_reply_button.rs` (`HistoryViewReplyButtonView`)
- `Fabushi/SourceFiles/history/view/history_view_reply_button.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_reply_button.rs` (`HistoryViewReplyButtonView`)
- `Fabushi/SourceFiles/history/view/history_view_requests_bar.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_requests_bar.rs` (`HistoryViewRequestsBarView`)
- `Fabushi/SourceFiles/history/view/history_view_requests_bar.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_requests_bar.rs` (`HistoryViewRequestsBarView`)
- `Fabushi/SourceFiles/history/view/history_view_rich_quote.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_rich_quote.rs` (`HistoryViewRichQuoteView`)
- `Fabushi/SourceFiles/history/view/history_view_rich_quote.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_rich_quote.rs` (`HistoryViewRichQuoteView`)
- `Fabushi/SourceFiles/history/view/history_view_schedule_box.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_schedule_box.rs` (`HistoryViewScheduleBoxView`)
- `Fabushi/SourceFiles/history/view/history_view_schedule_box.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_schedule_box.rs` (`HistoryViewScheduleBoxView`)
- `Fabushi/SourceFiles/history/view/history_view_scheduled_section.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_scheduled_section.rs` (`HistoryViewScheduledSectionView`)
- `Fabushi/SourceFiles/history/view/history_view_scheduled_section.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_scheduled_section.rs` (`HistoryViewScheduledSectionView`)
- `Fabushi/SourceFiles/history/view/history_view_self_forwards_tagger.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_self_forwards_tagger.rs` (`HistoryViewSelfForwardsTaggerView`)
- `Fabushi/SourceFiles/history/view/history_view_self_forwards_tagger.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_self_forwards_tagger.rs` (`HistoryViewSelfForwardsTaggerView`)
- `Fabushi/SourceFiles/history/view/history_view_send_action.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_send_action.rs` (`HistoryViewSendActionView`)
- `Fabushi/SourceFiles/history/view/history_view_send_action.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_send_action.rs` (`HistoryViewSendActionView`)
- `Fabushi/SourceFiles/history/view/history_view_service_message.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_service_message.rs` (`HistoryViewServiceMessageView`)
- `Fabushi/SourceFiles/history/view/history_view_service_message.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_service_message.rs` (`HistoryViewServiceMessageView`)
- `Fabushi/SourceFiles/history/view/history_view_sponsored_click_handler.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_sponsored_click_handler.rs` (`HistoryViewSponsoredClickHandlerView`)
- `Fabushi/SourceFiles/history/view/history_view_sponsored_click_handler.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_sponsored_click_handler.rs` (`HistoryViewSponsoredClickHandlerView`)
- `Fabushi/SourceFiles/history/view/history_view_sticker_toast.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_sticker_toast.rs` (`HistoryViewStickerToastView`)
- `Fabushi/SourceFiles/history/view/history_view_sticker_toast.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_sticker_toast.rs` (`HistoryViewStickerToastView`)
- `Fabushi/SourceFiles/history/view/history_view_subsection_tabs.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_subsection_tabs.rs` (`HistoryViewSubsectionTabsView`)
- `Fabushi/SourceFiles/history/view/history_view_subsection_tabs.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_subsection_tabs.rs` (`HistoryViewSubsectionTabsView`)
- `Fabushi/SourceFiles/history/view/history_view_summary_header.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_summary_header.rs` (`HistoryViewSummaryHeaderView`)
- `Fabushi/SourceFiles/history/view/history_view_summary_header.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_summary_header.rs` (`HistoryViewSummaryHeaderView`)
- `Fabushi/SourceFiles/history/view/history_view_text_helper.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_text_helper.rs` (`HistoryViewTextHelperView`)
- `Fabushi/SourceFiles/history/view/history_view_text_helper.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_text_helper.rs` (`HistoryViewTextHelperView`)
- `Fabushi/SourceFiles/history/view/history_view_top_bar_widget.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_top_bar_widget.rs` (`HistoryViewTopBarWidgetView`)
- `Fabushi/SourceFiles/history/view/history_view_top_bar_widget.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_top_bar_widget.rs` (`HistoryViewTopBarWidgetView`)
- `Fabushi/SourceFiles/history/view/history_view_top_peers_selector.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_top_peers_selector.rs` (`HistoryViewTopPeersSelectorView`)
- `Fabushi/SourceFiles/history/view/history_view_top_peers_selector.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_top_peers_selector.rs` (`HistoryViewTopPeersSelectorView`)
- `Fabushi/SourceFiles/history/view/history_view_touch_scroll.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_touch_scroll.rs` (`HistoryViewTouchScrollView`)
- `Fabushi/SourceFiles/history/view/history_view_touch_scroll.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_touch_scroll.rs` (`HistoryViewTouchScrollView`)
- `Fabushi/SourceFiles/history/view/history_view_transcribe_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_transcribe_button.rs` (`HistoryViewTranscribeButtonView`)
- `Fabushi/SourceFiles/history/view/history_view_transcribe_button.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_transcribe_button.rs` (`HistoryViewTranscribeButtonView`)
- `Fabushi/SourceFiles/history/view/history_view_translate_bar.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_translate_bar.rs` (`HistoryViewTranslateBarView`)
- `Fabushi/SourceFiles/history/view/history_view_translate_bar.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_translate_bar.rs` (`HistoryViewTranslateBarView`)
- `Fabushi/SourceFiles/history/view/history_view_translate_tracker.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_translate_tracker.rs` (`HistoryViewTranslateTrackerView`)
- `Fabushi/SourceFiles/history/view/history_view_translate_tracker.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_translate_tracker.rs` (`HistoryViewTranslateTrackerView`)
- `Fabushi/SourceFiles/history/view/history_view_view_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_view_button.rs` (`HistoryViewViewButtonView`)
- `Fabushi/SourceFiles/history/view/history_view_view_button.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_view_button.rs` (`HistoryViewViewButtonView`)
- `Fabushi/SourceFiles/history/view/history_view_webpage_preview.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_webpage_preview.rs` (`HistoryViewWebpagePreviewView`)
- `Fabushi/SourceFiles/history/view/history_view_webpage_preview.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_webpage_preview.rs` (`HistoryViewWebpagePreviewView`)
- `Fabushi/SourceFiles/history/view/history_view_welcome_messages_section.cpp` -> `crates/fabushi_desktop/src/views/stage/view/history_view_welcome_messages_section.rs` (`HistoryViewWelcomeMessagesSectionView`)
- `Fabushi/SourceFiles/history/view/history_view_welcome_messages_section.h` -> `crates/fabushi_desktop/src/views/stage/view/history_view_welcome_messages_section.rs` (`HistoryViewWelcomeMessagesSectionView`)
- `Fabushi/SourceFiles/history/view/media/history_view_birthday_suggestion.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_birthday_suggestion.rs` (`HistoryViewBirthdaySuggestionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_birthday_suggestion.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_birthday_suggestion.rs` (`HistoryViewBirthdaySuggestionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_call.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_call.rs` (`HistoryViewCallViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_call.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_call.rs` (`HistoryViewCallViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_community_added.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_community_added.rs` (`HistoryViewCommunityAddedViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_community_added.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_community_added.rs` (`HistoryViewCommunityAddedViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_contact.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_contact.rs` (`HistoryViewContactViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_contact.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_contact.rs` (`HistoryViewContactViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_custom_emoji.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_custom_emoji.rs` (`HistoryViewCustomEmojiViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_custom_emoji.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_custom_emoji.rs` (`HistoryViewCustomEmojiViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_dice.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_dice.rs` (`HistoryViewDiceViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_dice.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_dice.rs` (`HistoryViewDiceViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_document.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_document.rs` (`HistoryViewDocumentViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_document.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_document.rs` (`HistoryViewDocumentViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_ephemeral_plate.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_ephemeral_plate.rs` (`HistoryViewEphemeralPlateViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_ephemeral_plate.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_ephemeral_plate.rs` (`HistoryViewEphemeralPlateViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_file.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_file.rs` (`HistoryViewFileViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_file.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_file.rs` (`HistoryViewFileViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_game.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_game.rs` (`HistoryViewGameViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_game.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_game.rs` (`HistoryViewGameViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_gif.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_gif.rs` (`HistoryViewGifViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_gif.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_gif.rs` (`HistoryViewGifViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_giveaway.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_giveaway.rs` (`HistoryViewGiveawayViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_giveaway.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_giveaway.rs` (`HistoryViewGiveawayViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_gram_transfer.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_gram_transfer.rs` (`HistoryViewGramTransferViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_gram_transfer.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_gram_transfer.rs` (`HistoryViewGramTransferViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_invoice.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_invoice.rs` (`HistoryViewInvoiceViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_invoice.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_invoice.rs` (`HistoryViewInvoiceViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_large_emoji.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_large_emoji.rs` (`HistoryViewLargeEmojiViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_large_emoji.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_large_emoji.rs` (`HistoryViewLargeEmojiViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_location.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_location.rs` (`HistoryViewLocationViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_location.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_location.rs` (`HistoryViewLocationViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media.rs` (`HistoryViewMediaViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media.rs` (`HistoryViewMediaViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_common.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_common.rs` (`HistoryViewMediaCommonViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_common.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_common.rs` (`HistoryViewMediaCommonViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_generic.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_generic.rs` (`HistoryViewMediaGenericViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_generic.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_generic.rs` (`HistoryViewMediaGenericViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_grouped.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_grouped.rs` (`HistoryViewMediaGroupedViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_grouped.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_grouped.rs` (`HistoryViewMediaGroupedViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_spoiler.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_spoiler.rs` (`HistoryViewMediaSpoilerViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_spoiler.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_spoiler.rs` (`HistoryViewMediaSpoilerViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_unwrapped.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_unwrapped.rs` (`HistoryViewMediaUnwrappedViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_media_unwrapped.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_media_unwrapped.rs` (`HistoryViewMediaUnwrappedViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_no_forwards_request.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_no_forwards_request.rs` (`HistoryViewNoForwardsRequestViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_no_forwards_request.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_no_forwards_request.rs` (`HistoryViewNoForwardsRequestViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_photo.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_photo.rs` (`HistoryViewPhotoViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_photo.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_photo.rs` (`HistoryViewPhotoViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_poll.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_poll.rs` (`HistoryViewPollViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_poll.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_poll.rs` (`HistoryViewPollViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_premium_gift.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_premium_gift.rs` (`HistoryViewPremiumGiftViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_premium_gift.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_premium_gift.rs` (`HistoryViewPremiumGiftViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_save_document_action.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_save_document_action.rs` (`HistoryViewSaveDocumentActionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_save_document_action.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_save_document_action.rs` (`HistoryViewSaveDocumentActionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_service_box.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_service_box.rs` (`HistoryViewServiceBoxViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_service_box.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_service_box.rs` (`HistoryViewServiceBoxViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_similar_channels.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_similar_channels.rs` (`HistoryViewSimilarChannelsViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_similar_channels.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_similar_channels.rs` (`HistoryViewSimilarChannelsViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_slot_machine.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_slot_machine.rs` (`HistoryViewSlotMachineViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_slot_machine.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_slot_machine.rs` (`HistoryViewSlotMachineViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_sticker.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_sticker.rs` (`HistoryViewStickerViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_sticker.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_sticker.rs` (`HistoryViewStickerViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_sticker_player.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_sticker_player.rs` (`HistoryViewStickerPlayerViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_sticker_player.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_sticker_player.rs` (`HistoryViewStickerPlayerViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_sticker_player_abstract.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_sticker_player_abstract.rs` (`HistoryViewStickerPlayerAbstractViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_story_mention.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_story_mention.rs` (`HistoryViewStoryMentionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_story_mention.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_story_mention.rs` (`HistoryViewStoryMentionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_suggest_decision.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_suggest_decision.rs` (`HistoryViewSuggestDecisionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_suggest_decision.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_suggest_decision.rs` (`HistoryViewSuggestDecisionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_theme_document.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_theme_document.rs` (`HistoryViewThemeDocumentViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_theme_document.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_theme_document.rs` (`HistoryViewThemeDocumentViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_todo_list.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_todo_list.rs` (`HistoryViewTodoListViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_todo_list.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_todo_list.rs` (`HistoryViewTodoListViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_unique_gift.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_unique_gift.rs` (`HistoryViewUniqueGiftViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_unique_gift.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_unique_gift.rs` (`HistoryViewUniqueGiftViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_unsupported_notice.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_unsupported_notice.rs` (`HistoryViewUnsupportedNoticeViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_unsupported_notice.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_unsupported_notice.rs` (`HistoryViewUnsupportedNoticeViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_userpic_suggestion.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_userpic_suggestion.rs` (`HistoryViewUserpicSuggestionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_userpic_suggestion.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_userpic_suggestion.rs` (`HistoryViewUserpicSuggestionViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_video_message_seek.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_video_message_seek.rs` (`HistoryViewVideoMessageSeekViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_video_message_seek.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_video_message_seek.rs` (`HistoryViewVideoMessageSeekViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_video_status.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_video_status.rs` (`HistoryViewVideoStatusViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_video_status.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_video_status.rs` (`HistoryViewVideoStatusViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_web_page.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_web_page.rs` (`HistoryViewWebPageViewMedia`)
- `Fabushi/SourceFiles/history/view/media/history_view_web_page.h` -> `crates/fabushi_desktop/src/views/stage/view/media/history_view_web_page.rs` (`HistoryViewWebPageViewMedia`)
- `Fabushi/SourceFiles/history/view/media/menu/history_view_poll_menu.cpp` -> `crates/fabushi_desktop/src/views/stage/view/media/menu/history_view_poll_menu.rs` (`HistoryViewPollMenuViewMediaMenu`)
- `Fabushi/SourceFiles/history/view/media/menu/history_view_poll_menu.h` -> `crates/fabushi_desktop/src/views/stage/view/media/menu/history_view_poll_menu.rs` (`HistoryViewPollMenuViewMediaMenu`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions.cpp` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions.rs` (`HistoryViewReactionsViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions.h` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions.rs` (`HistoryViewReactionsViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_button.cpp` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_button.rs` (`HistoryViewReactionsButtonViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_button.h` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_button.rs` (`HistoryViewReactionsButtonViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_list.cpp` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_list.rs` (`HistoryViewReactionsListViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_list.h` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_list.rs` (`HistoryViewReactionsListViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_selector.cpp` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_selector.rs` (`HistoryViewReactionsSelectorViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_selector.h` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_selector.rs` (`HistoryViewReactionsSelectorViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_strip.cpp` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_strip.rs` (`HistoryViewReactionsStripViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_strip.h` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_strip.rs` (`HistoryViewReactionsStripViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_tabs.cpp` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_tabs.rs` (`HistoryViewReactionsTabsViewReactions`)
- `Fabushi/SourceFiles/history/view/reactions/history_view_reactions_tabs.h` -> `crates/fabushi_desktop/src/views/stage/view/reactions/history_view_reactions_tabs.rs` (`HistoryViewReactionsTabsViewReactions`)

---

## Verification & Acceptance Plan
- Unit tests: `history_core_subsystem_tests.rs` covering state machines, bounds calculations, unread lists, toast durations, pull-to-channel easing, selection offsets, and drag target metrics.
- Gate 6.2 Burndown: Boilerplate stubs in the 17 assigned Slice 1 target files drop from 17 to 0.
- Gate 6.6 Zero-Omission: 302/302 upstream source files from `history.json` accounted for (100% coverage).