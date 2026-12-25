# Module 08 (ui & boxes) — Slice 5: Chat Styling, Badges & UI Controls Design Spec

## 1. Subsystem Architecture Overview

Module 08 Slice 5 governs the chat visual styling, bubble geometry, unread badge counters, userpic presentation, and conversational UI controls within the Fabushi GPUI desktop client.
This specification derives directly from upstream Fabushi Desktop C++ sources in:
- `Fabushi/SourceFiles/ui/chat/` (69 files: chat style, theme, bubble margins, group call bars, attach preview pipeline)
- `Fabushi/SourceFiles/ui/controls/` (94 files: action buttons, download progress bar, jump down badge, toast animations, ratings)
- `Fabushi/SourceFiles/ui/` root styling helpers (23 files: cached round corner masks, unread counter formatting, userpic stacking, filter icons)

### Architectural Invariants & GPUI Translation
1. **Corner Rounding & Clipping Cache** (`cached_round_corners.rs`): Upstream `ui/cached_round_corners.cpp:L30-L53` caches 4 corner masks with 3x radius canvas. In GPUI, high-DPI scaling and corner radius paths (`CornersPixmaps`) are precomputed for `BoxCorners`, `MenuCorners`, `DateCorners`, `OverviewVideoCorners`, `ForwardCorners`, and document bubbles.
2. **Badge Capsule Metrics** (`unread_badge.rs`, `unread_badge_paint.rs`): Upstream `unread_badge_paint.cpp:L97-L134` constructs a capsule with two half-circles and a variable-width horizontal bar (`bar = width - 2 * (size / 2)`). It computes 6 palette states via `index = (muted ? 0x03 : 0x00) + (active ? 0x02 : (selected ? 0x01 : 0x00))`.
3. **Counter Formatting** (`unread_counter_format.rs`): Upstream `unread_counter_format.cpp:L10-L37` implements exact string representations: narrow overflow thresholds at `> 999` (`"99+"` with mentions/reactions) and `> 999999` (`"99999+"`), plus compact K/M/B metric prefixes.
4. **Userpic Stacking Geometry** (`userpic_view.rs`): Upstream `userpic_view.cpp:L18-L32` defines precise geometric layout for community card stacking: `kPeek = 0.3`, `kCover = 0.5`, `kPivotY = 0.75`, `kCard1Scale = 0.82`, `kCard1Angle = -9.0°`, `kCard1Radius = 0.22`, `kCard1Opacity = 0.5`, `kCard2Scale = 0.70`, `kCard2Angle = -16.0°`, `kCard2Radius = 0.16`, `kCard2Opacity = 0.3`, and `kGap = 0.02`. `ForumUserpicRadiusMultiplier()` returns `0.3`.
5. **Chat Style Radius & Metrics** (`chat_style.rs`): Upstream `chat_style.cpp:L94-L117` derives service bubble radius: `HistoryServiceMsgRadius() = minMessageHeight / 2`, `HistoryServiceMsgInvertedRadius() = minRowHeight - radius`, and `HistoryServiceMsgInvertedShrink() = (invertedRadius * 2) / 3`. Quote outline opacities: `kDefaultBgOpacity = 0.12`, `kDefaultOutline1Opacity = 0.90`, `kDefaultOutline2Opacity = 0.30`, `kDefaultOutline3Opacity = 0.60`.
6. **Group Call Bar Time Formatting** (`group_call_bar.rs`): Upstream `group_call_bar.cpp:L67-L106` formats countdowns: `left >= 86400s` as days, `hours > 0` as `HH:MM:SS`, otherwise `MM:SS`, prefixing `\u{2212}` (minus sign) when scheduled time is late.
7. **Attach Preparation & Albums** (`attach_prepare.rs`): Upstream `attach_prepare.cpp:L31-L33` enforces `kMaxAlbumCount = 10` items and `kStandardPhotoSideLimit = 1280` px standard photo constraint.

## 2. Upstream C++ Source Files Reading Manifest

### 2.1 Root UI Helpers & Styling (`Fabushi/SourceFiles/ui/`)
- `Fabushi/SourceFiles/ui/cached_round_corners.h` (82 lines): `CachedRoundCorners` enum (Box, Menu, Date, Overview, Forward, Doc1..4), `CornersPixmaps`, `CachedCornerRadius` tags (Small, ThumbSmall, ThumbLarge, BubbleSmall, BubbleLarge).
- `Fabushi/SourceFiles/ui/cached_round_corners.cpp` (285 lines, `L30-L53, L113-L184, L190-L215`): Precomputed corner mask rasterization (`PrepareCorners` on 3r x (3r + s) canvas), 9-slice corner filling (`FillRoundRect`), and shadow offsets (`FillRoundShadow`). Target: `crates/fabushi_desktop/src/components/ui/cached_round_corners.rs` (`CachedRoundCorners`).
- `Fabushi/SourceFiles/ui/unread_badge.h` (119 lines): `UnreadBadge` widget interface, `BotVerifyDetails`, `PeerBadge::Descriptor`, `TextBadgeType` (Scam, Fake, Direct).
- `Fabushi/SourceFiles/ui/unread_badge.cpp` (491 lines, `L27-L29, L130-L162, L173-L232`): `kPlayStatusLimit = 2`, `kBotVerifiedScale = 0.88`, badge baseline calculation `((size - font.height) / 2) + font.ascent`, scam/fake text badge drawing. Target: `crates/fabushi_desktop/src/components/ui/unread_badge.rs` (`UnreadBadge`).
- `Fabushi/SourceFiles/ui/unread_badge_paint.h` (51 lines): `UnreadBadgeSize` (Dialogs, MainMenu, HistoryToDown, StickersPanel, ReactionInDialogs, PollInDialogs, kCount = 8), `UnreadBadgeStyle`.
- `Fabushi/SourceFiles/ui/unread_badge_paint.cpp` (193 lines, `L89-L134`): `ComputeUnreadBadgeText` truncation, capsule mask colorization with 6 state indices `(muted ? 0x03 : 0x00) + (active ? 0x02 : (selected ? 0x01 : 0x00))`. Target: `crates/fabushi_desktop/src/components/ui/unread_badge_paint.rs` (`UnreadBadgePaint`).
- `Fabushi/SourceFiles/ui/unread_counter_format.h` (15 lines): Signatures for `FormatUnreadCounter` and `FormatUnreadCounterShort`.
- `Fabushi/SourceFiles/ui/unread_counter_format.cpp` (37 lines, `L10-L37`): Narrow threshold `99+` (>999 with mention) and `99999+` (>999999), metric scaling `K`, `M`, `B`. Target: `crates/fabushi_desktop/src/components/ui/unread_counter_format.rs` (`UnreadCounterFormat`).
- `Fabushi/SourceFiles/ui/userpic_view.h` (67 lines): `PeerUserpicView`, `PeerUserpicShape` (Auto, Circle, Forum, Monoforum), `CommunityUserpicEffect`.
- `Fabushi/SourceFiles/ui/userpic_view.cpp` (196 lines, `L18-L32, L34-L37, L38-L128`): Community card fan rotation: `kPeek = 0.3`, `kCover = 0.5`, `kPivotY = 0.75`, `kCard1Scale = 0.82`, `kCard1Angle = -9.0°`, `kCard1Radius = 0.22`, `kCard2Scale = 0.70`, `kCard2Angle = -16.0°`, `kCard2Radius = 0.16`, `ForumUserpicRadiusMultiplier() = 0.3`. Target: `crates/fabushi_desktop/src/components/ui/userpic_view.rs` (`UserpicView`).
- `Fabushi/SourceFiles/ui/empty_userpic.h` (158 lines): `EmptyUserpic` procedural fallback avatar generator with color indices and initial monogram.
- `Fabushi/SourceFiles/ui/empty_userpic.cpp` (728 lines, `L50-L120`): Monogram font measurement, gradient generation from peer ID hash. Target: `crates/fabushi_desktop/src/components/ui/empty_userpic.rs` (`EmptyUserpic`).
- `Fabushi/SourceFiles/ui/filter_icon_panel.h` (95 lines): `FilterIconPanel`, popup animation, `FilterIconChosen`.
- `Fabushi/SourceFiles/ui/filter_icon_panel.cpp` (477 lines, `L25-L67, L108-L125`): `kHideTimeoutMs = 300`, `kIconsPerRow = 6`, array of 30 icons (Cat, Book, Money, Game, etc.). Target: `crates/fabushi_desktop/src/components/ui/filter_icon_panel.rs` (`FilterIconPanel`).
- `Fabushi/SourceFiles/ui/filter_icons.h` (81 lines): Filter icon enumeration and icon paint routines.
- `Fabushi/SourceFiles/ui/filter_icons.cpp` (341 lines, `L40-L110`): SVG icon rendering with custom palette tinting. Target: `crates/fabushi_desktop/src/components/ui/filter_icons.rs` (`FilterIcons`).
- `Fabushi/SourceFiles/ui/filter_icons.style` (132 lines): Style metrics for folder icons. Target: `crates/fabushi_desktop/src/theme/ui/filter_icons_style.rs`.
- `Fabushi/SourceFiles/ui/color_contrast.h` (28 lines): Contrast ratio calculation helpers.
- `Fabushi/SourceFiles/ui/color_contrast.cpp` (140 lines, `L20-L80`): WCAG luminance calculation for readability. Target: `crates/fabushi_desktop/src/components/ui/color_contrast.rs` (`ColorContrast`).
- `Fabushi/SourceFiles/ui/color_int_conversion.h` (24 lines): RGB int bit-packing converters.
- `Fabushi/SourceFiles/ui/color_int_conversion.cpp` (65 lines, `L10-L40`): Hex string and integer conversions. Target: `crates/fabushi_desktop/src/components/ui/color_int_conversion.rs` (`ColorIntConversion`).
- `Fabushi/SourceFiles/ui/color_indices.style` (45 lines): Peer color palette indices. Target: `crates/fabushi_desktop/src/theme/ui/color_indices_style.rs`.
- `Fabushi/SourceFiles/ui/menu_icons.style` (60 lines): Context menu icon styles. Target: `crates/fabushi_desktop/src/theme/ui/menu_icons_style.rs`.
- `Fabushi/SourceFiles/ui/td_common.style` (70 lines): Common desktop styles. Target: `crates/fabushi_desktop/src/theme/ui/td_common_style.rs`.

### 2.2 Chat Visual Styling & Bars (`Fabushi/SourceFiles/ui/chat/`)
- `Fabushi/SourceFiles/ui/chat/chat.style` (1120 lines): Comprehensive styles for chat bubbles, history items, media blocks, service messages. Target: `crates/fabushi_desktop/src/theme/ui/chat_style_tokens.rs`.
- `Fabushi/SourceFiles/ui/chat/chat_style.h` (831 lines): Core definitions for `ChatStyle`, `MessageStyle`, `MessageImageStyle`, `ChatPaintContext`.
- `Fabushi/SourceFiles/ui/chat/chat_style.cpp` (1632 lines, `L56-L70, L94-L117, L119-L141`): Quote styling opacities (`kDefaultBgOpacity = 0.12`, `kDefaultOutline1Opacity = 0.9`, etc.), service message bubble radius, inverted radius, and outline palette indices. Target: `crates/fabushi_desktop/src/components/ui/chat/chat_style.rs` (`ChatStyleChat`).
- `Fabushi/SourceFiles/ui/chat/chat_style.style` (410 lines): Visual layout definitions for chat styling. Target: `crates/fabushi_desktop/src/theme/ui/chat_style_metrics.rs`.
- `Fabushi/SourceFiles/ui/chat/chat_style_radius.h` (25 lines): Radius calculation helper definitions.
- `Fabushi/SourceFiles/ui/chat/chat_style_radius.cpp` (55 lines, `L15-L45`): Message bubble corner radius computation with responsive scale. Target: `crates/fabushi_desktop/src/components/ui/chat/chat_style_radius.rs` (`ChatStyleRadiusChat`).
- `Fabushi/SourceFiles/ui/chat/chat_theme.h` (185 lines): `ChatTheme` struct with background image, pattern, palette overrides.
- `Fabushi/SourceFiles/ui/chat/chat_theme.cpp` (890 lines, `L40-L120`): Wallpaper background tiling, parallax blur, and theme transitions. Target: `crates/fabushi_desktop/src/components/ui/chat/chat_theme.rs` (`ChatThemeChat`).
- `Fabushi/SourceFiles/ui/chat/chat_theme_readability.h` (35 lines): Theme readability checks for dark/light contrast.
- `Fabushi/SourceFiles/ui/chat/chat_theme_readability.cpp` (380 lines, `L30-L90`): Luminance validation and bubble contrast adjustment. Target: `crates/fabushi_desktop/src/components/ui/chat/chat_theme_readability.rs` (`ChatThemeReadabilityChat`).
- `Fabushi/SourceFiles/ui/chat/chats_filter_tag.h` (30 lines): Filter tag pill drawing interface.
- `Fabushi/SourceFiles/ui/chat/chats_filter_tag.cpp` (215 lines, `L20-L75`): Folder pill tag geometry and color badge render. Target: `crates/fabushi_desktop/src/components/ui/chat/chats_filter_tag.rs` (`ChatsFilterTagChat`).
- `Fabushi/SourceFiles/ui/chat/choose_send_as.h` (45 lines): Send-as peer chooser dropdown.
- `Fabushi/SourceFiles/ui/chat/choose_send_as.cpp` (245 lines, `L30-L95`): Dropdown panel for switching author identity. Target: `crates/fabushi_desktop/src/components/ui/chat/choose_send_as.rs` (`ChooseSendAsChat`).
- `Fabushi/SourceFiles/ui/chat/choose_theme_controller.h` (65 lines): Theme preview and selection sheet controller.
- `Fabushi/SourceFiles/ui/chat/choose_theme_controller.cpp` (590 lines, `L50-L140`): Carousel theme switcher with live wallpaper rendering. Target: `crates/fabushi_desktop/src/components/ui/chat/choose_theme_controller.rs` (`ChooseThemeControllerChat`).
- `Fabushi/SourceFiles/ui/chat/forward_options_box.h` (25 lines): Forward options dialog interface.
- `Fabushi/SourceFiles/ui/chat/forward_options_box.cpp` (55 lines, `L15-L48`): Forwarding modal with hide-author / hide-caption options. Target: `crates/fabushi_desktop/src/components/ui/chat/forward_options_box.rs` (`ForwardOptionsBoxChat`).
- `Fabushi/SourceFiles/ui/chat/group_call_bar.h` (121 lines): `GroupCallBarContent`, `GroupCallScheduledLeft`, `GroupCallBar`.
- `Fabushi/SourceFiles/ui/chat/group_call_bar.cpp` (461 lines, `L67-L106, L110-L160`): Real-time countdown timer formatting (`days`, `HH:MM:SS`, `MM:SS`, late `\u{2212}` minus sign), slide-in animation. Target: `crates/fabushi_desktop/src/components/ui/chat/group_call_bar.rs` (`GroupCallBarChat`).
- `Fabushi/SourceFiles/ui/chat/group_call_userpics.h` (50 lines): Overlapping avatar cluster for voice call bars.
- `Fabushi/SourceFiles/ui/chat/group_call_userpics.cpp` (310 lines, `L30-L95`): Animated blob waves and speaker pulse glow. Target: `crates/fabushi_desktop/src/components/ui/chat/group_call_userpics.rs` (`GroupCallUserpicsChat`).
- `Fabushi/SourceFiles/ui/chat/message_bar.h` (75 lines): Persistent pinned / replied banner bar above composer.
- `Fabushi/SourceFiles/ui/chat/message_bar.cpp` (460 lines, `L40-L120`): Slide-wrap container with dismiss button and reply thumbnail. Target: `crates/fabushi_desktop/src/components/ui/chat/message_bar.rs` (`MessageBarChat`).
- `Fabushi/SourceFiles/ui/chat/message_bubble.h` (110 lines): Bubble outline paths, corners, and tail geometry.
- `Fabushi/SourceFiles/ui/chat/message_bubble.cpp` (410 lines, `L30-L115`): Bubble path rasterization with incoming/outgoing tails. Target: `crates/fabushi_desktop/src/components/ui/chat/message_bubble.rs` (`MessageBubbleChat`).
- `Fabushi/SourceFiles/ui/chat/more_chats_bar.h` (45 lines): Forum / folder "More Chats" banner.
- `Fabushi/SourceFiles/ui/chat/more_chats_bar.cpp` (145 lines, `L20-L65`): Multi-channel unread indicator bar. Target: `crates/fabushi_desktop/src/components/ui/chat/more_chats_bar.rs` (`MoreChatsBarChat`).
- `Fabushi/SourceFiles/ui/chat/pinned_bar.h` (55 lines): Pinned message index bar with sequential browsing.
- `Fabushi/SourceFiles/ui/chat/pinned_bar.cpp` (195 lines, `L25-L80`): Multiple pinned message switcher with smooth fade. Target: `crates/fabushi_desktop/src/components/ui/chat/pinned_bar.rs` (`PinnedBarChat`).
- `Fabushi/SourceFiles/ui/chat/requests_bar.h` (50 lines): Channel join request banner bar.
- `Fabushi/SourceFiles/ui/chat/requests_bar.cpp` (170 lines, `L25-L70`): Pending subscriber requests notification bar. Target: `crates/fabushi_desktop/src/components/ui/chat/requests_bar.rs` (`RequestsBarChat`).
- `Fabushi/SourceFiles/ui/chat/sponsored_message_bar.h` (25 lines): Sponsored promotional message bar.
- `Fabushi/SourceFiles/ui/chat/sponsored_message_bar.cpp` (290 lines, `L35-L95`): Ad tag banner with report / hide controls. Target: `crates/fabushi_desktop/src/components/ui/chat/sponsored_message_bar.rs` (`SponsoredMessageBarChat`).
- `Fabushi/SourceFiles/ui/chat/torn_edge.h` (25 lines): Jagged paper edge separator for IV and long text snippets.
- `Fabushi/SourceFiles/ui/chat/torn_edge.cpp` (60 lines, `L15-L45`): Procedural tooth path generator. Target: `crates/fabushi_desktop/src/components/ui/chat/torn_edge.rs` (`TornEdgeChat`).
- `Fabushi/SourceFiles/ui/chat/unsupported_notice.h` (30 lines): Future message protocol fallback notice banner.
- `Fabushi/SourceFiles/ui/chat/unsupported_notice.cpp` (135 lines, `L20-L60`): Fallback warning box with update link. Target: `crates/fabushi_desktop/src/components/ui/chat/unsupported_notice.rs` (`UnsupportedNoticeChat`).

### 2.3 Attach Preview & Preparation (`Fabushi/SourceFiles/ui/chat/attach/`)
- `Fabushi/SourceFiles/ui/chat/attach/attach_prepare.h` (223 lines): `PreparedFile`, `PreparedList`, `PreparedGroup`, `PreparedBundle`, `AlbumType`.
- `Fabushi/SourceFiles/ui/chat/attach/attach_prepare.cpp` (688 lines, `L31-L33, L53-L104, L106-L135`): `kMaxAlbumCount = 10`, `kStandardPhotoSideLimit = 1280`, `HighQualityBadgeImage ("HD")`, `AnimatedBadgeImage ("GIF")`, album partitioning (`DivideByGroups`). Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_prepare.rs` (`AttachPrepareChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_controls.h` (54 lines): Attachment control buttons (rotate, crop, edit, delete).
- `Fabushi/SourceFiles/ui/chat/attach/attach_controls.cpp` (137 lines, `L20-L75`): Quick edit action strip for media attachments. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_controls.rs` (`AttachControlsChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_album_preview.h` (142 lines): Multi-item media album grid layout previewer.
- `Fabushi/SourceFiles/ui/chat/attach/attach_album_preview.cpp` (715 lines, `L40-L160`): Drag-and-drop reordering and collage grid calculation. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_album_preview.rs` (`AttachAlbumPreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_album_thumbnail.h` (155 lines): Individual thumbnail item inside album preview.
- `Fabushi/SourceFiles/ui/chat/attach/attach_album_thumbnail.cpp` (770 lines, `L35-L120`): Thumbnail crop, spoiler mask, and TTL badge overlay. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_album_thumbnail.rs` (`AttachAlbumThumbnailChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_abstract_single_preview.h` (24 lines): Abstract base class for single attachment previews. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_abstract_single_preview.rs` (`AttachAbstractSinglePreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_abstract_single_file_preview.h` (105 lines): Base class for document attachment preview.
- `Fabushi/SourceFiles/ui/chat/attach/attach_abstract_single_file_preview.cpp` (390 lines, `L30-L110`): Document metadata extraction and progress indicator. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_abstract_single_file_preview.rs` (`AttachAbstractSingleFilePreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_abstract_single_media_preview.h` (104 lines): Base class for image/video attachment preview.
- `Fabushi/SourceFiles/ui/chat/attach/attach_abstract_single_media_preview.cpp` (358 lines, `L35-L120`): Aspect ratio scaling and thumbnail generation. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_abstract_single_media_preview.rs` (`AttachAbstractSingleMediaPreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_single_file_preview.h` (41 lines): Single document attachment view.
- `Fabushi/SourceFiles/ui/chat/attach/attach_single_file_preview.cpp` (125 lines, `L20-L70`): File icon and file name layout. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_single_file_preview.rs` (`AttachSingleFilePreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_single_media_preview.h` (45 lines): Single photo/video attachment view.
- `Fabushi/SourceFiles/ui/chat/attach/attach_single_media_preview.cpp` (165 lines, `L25-L80`): Large media thumbnail with dimension constraints. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_single_media_preview.rs` (`AttachSingleMediaPreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_item_single_file_preview.h` (41 lines): Item-level document wrapper.
- `Fabushi/SourceFiles/ui/chat/attach/attach_item_single_file_preview.cpp` (115 lines, `L20-L65`): Single document bubble geometry. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_item_single_file_preview.rs` (`AttachItemSingleFilePreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_item_single_media_preview.h` (71 lines): Item-level photo/video wrapper.
- `Fabushi/SourceFiles/ui/chat/attach/attach_item_single_media_preview.cpp` (238 lines, `L30-L90`): Media bubble geometry with interactive actions. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_item_single_media_preview.rs` (`AttachItemSingleMediaPreviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_send_files_way.h` (75 lines): File compression choice (`SendFilesWay`: AsPhotos, AsFiles, etc.).
- `Fabushi/SourceFiles/ui/chat/attach/attach_send_files_way.cpp` (65 lines, `L15-L50`): Option toggles for album grouping and photo compression. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_send_files_way.rs` (`AttachSendFilesWayChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_extensions.h` (14 lines): Extension checking utility.
- `Fabushi/SourceFiles/ui/chat/attach/attach_extensions.cpp` (30 lines, `L10-L28`): MIME type and file extension matching. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_extensions.rs` (`AttachExtensionsChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_bot_downloads.h` (47 lines): WebApp file download bar.
- `Fabushi/SourceFiles/ui/chat/attach/attach_bot_downloads.cpp` (268 lines, `L30-L90`): WebApp document download progress. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_bot_downloads.rs` (`AttachBotDownloadsChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_bot_webview.h` (393 lines): Bot Mini App full-screen and sheet webview host.
- `Fabushi/SourceFiles/ui/chat/attach/attach_bot_webview.cpp` (3951 lines, `L100-L250`): Webview bridge, theme synchronization, fullscreen gestures. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_bot_webview.rs` (`AttachBotWebviewChatAttach`).
- `Fabushi/SourceFiles/ui/chat/attach/attach_bot_webview_linux_shell.h` (96 lines): Linux webview fallback host interface.
- `Fabushi/SourceFiles/ui/chat/attach/attach_bot_webview_linux_shell.cpp` (239 lines, `L30-L100`): Linux webkit2gtk process containment. Target: `crates/fabushi_desktop/src/components/ui/chat/attach/attach_bot_webview_linux_shell.rs` (`AttachBotWebviewLinuxShellChatAttach`).

### 2.4 Interactive Controls & Widgets (`Fabushi/SourceFiles/ui/controls/`)
- `Fabushi/SourceFiles/ui/controls/button_busy.h` (41 lines): Button busy spinner overlay.
- `Fabushi/SourceFiles/ui/controls/button_busy.cpp` (79 lines, `L15-L50`): Indeterminate progress spinner on primary buttons. Target: `crates/fabushi_desktop/src/components/ui/controls/button_busy.rs` (`ButtonBusyControls`).
- `Fabushi/SourceFiles/ui/controls/button_context_menu.h` (35 lines): Context menu binding helper for UI buttons.
- `Fabushi/SourceFiles/ui/controls/button_context_menu.cpp` (55 lines, `L15-L45`): Right-click and long-press menu triggering. Target: `crates/fabushi_desktop/src/components/ui/controls/button_context_menu.rs` (`ButtonContextMenuControls`).
- `Fabushi/SourceFiles/ui/controls/button_labels.h` (35 lines): Multi-line button label helpers.
- `Fabushi/SourceFiles/ui/controls/button_labels.cpp` (65 lines, `L15-L50`): Title and subtitle alignment within action buttons. Target: `crates/fabushi_desktop/src/components/ui/controls/button_labels.rs` (`ButtonLabelsControls`).
- `Fabushi/SourceFiles/ui/controls/call_button.h` (65 lines): Call control button with circular ripple and icon swap.
- `Fabushi/SourceFiles/ui/controls/call_button.cpp` (140 lines, `L25-L80`): End call, accept, and video switch buttons. Target: `crates/fabushi_desktop/src/components/ui/controls/call_button.rs` (`CallButtonControls`).
- `Fabushi/SourceFiles/ui/controls/call_mute_button.h` (50 lines): Microphone toggle button with volume levels.
- `Fabushi/SourceFiles/ui/controls/call_mute_button.cpp` (175 lines, `L30-L85`): Dynamic speaking wave glow around mute button. Target: `crates/fabushi_desktop/src/components/ui/controls/call_mute_button.rs` (`CallMuteButtonControls`).
- `Fabushi/SourceFiles/ui/controls/chat_service_checkbox.h` (30 lines): Styled checkbox for message service dialogues.
- `Fabushi/SourceFiles/ui/controls/chat_service_checkbox.cpp` (75 lines, `L15-L55`): Service checkbox with custom checkmark animation. Target: `crates/fabushi_desktop/src/components/ui/controls/chat_service_checkbox.rs` (`ChatServiceCheckboxControls`).
- `Fabushi/SourceFiles/ui/controls/compose_ai_button_factory.h` (30 lines): AI assistant quick-prompt button generator.
- `Fabushi/SourceFiles/ui/controls/compose_ai_button_factory.cpp` (85 lines, `L20-L65`): Gradient-bordered action pill for AI rewrites. Target: `crates/fabushi_desktop/src/components/ui/controls/compose_ai_button_factory.rs` (`ComposeAiButtonFactoryControls`).
- `Fabushi/SourceFiles/ui/controls/custom_emoji_toast_icon.h` (35 lines): Custom emoji icon renderer for toast popups.
- `Fabushi/SourceFiles/ui/controls/custom_emoji_toast_icon.cpp` (95 lines, `L20-L70`): Toast icon layout with custom sticker cache. Target: `crates/fabushi_desktop/src/components/ui/controls/custom_emoji_toast_icon.rs` (`CustomEmojiToastIconControls`).
- `Fabushi/SourceFiles/ui/controls/delete_message_context_action.h` (35 lines): Action handler for message deletion confirmations.
- `Fabushi/SourceFiles/ui/controls/delete_message_context_action.cpp` (110 lines, `L25-L80`): Multi-select delete action prompt. Target: `crates/fabushi_desktop/src/components/ui/controls/delete_message_context_action.rs` (`DeleteMessageContextActionControls`).
- `Fabushi/SourceFiles/ui/controls/download_bar.h` (78 lines): `DownloadBarProgress`, `DownloadBarContent`, `DownloadBar`.
- `Fabushi/SourceFiles/ui/controls/download_bar.cpp` (313 lines, `L21-L30, L67-L93, L95-L128`): Circular radial animation, thumbnail cache key matching, and finished state fade. Target: `crates/fabushi_desktop/src/components/ui/controls/download_bar.rs` (`DownloadBarControls`).
- `Fabushi/SourceFiles/ui/controls/dynamic_images_strip.h` (60 lines): Horizontal scrollable strip of dynamic image previews.
- `Fabushi/SourceFiles/ui/controls/dynamic_images_strip.cpp` (280 lines, `L30-L100`): Kinetic scrolling and item selection callback. Target: `crates/fabushi_desktop/src/components/ui/controls/dynamic_images_strip.rs` (`DynamicImagesStripControls`).
- `Fabushi/SourceFiles/ui/controls/emoji_button.h` (50 lines): Emoji picker toggle button next to composer input.
- `Fabushi/SourceFiles/ui/controls/emoji_button.cpp` (160 lines, `L25-L85`): Hover and active state icons with color transitions. Target: `crates/fabushi_desktop/src/components/ui/controls/emoji_button.rs` (`EmojiButtonControls`).
- `Fabushi/SourceFiles/ui/controls/emoji_button_factory.h` (30 lines): Factory helpers for composer accessory buttons.
- `Fabushi/SourceFiles/ui/controls/emoji_button_factory.cpp` (75 lines, `L15-L55`): Standard size and icon instantiator. Target: `crates/fabushi_desktop/src/components/ui/controls/emoji_button_factory.rs` (`EmojiButtonFactoryControls`).
- `Fabushi/SourceFiles/ui/controls/feature_list.h` (45 lines): Feature bullet list view with check icons.
- `Fabushi/SourceFiles/ui/controls/feature_list.cpp` (140 lines, `L25-L75`): Premium / boost feature item layout with custom bullets. Target: `crates/fabushi_desktop/src/components/ui/controls/feature_list.rs` (`FeatureListControls`).
- `Fabushi/SourceFiles/ui/controls/filter_link_header.h` (35 lines): Filter share link header box.
- `Fabushi/SourceFiles/ui/controls/filter_link_header.cpp` (115 lines, `L20-L65`): Folder name and chat count header. Target: `crates/fabushi_desktop/src/components/ui/controls/filter_link_header.rs` (`FilterLinkHeaderControls`).
- `Fabushi/SourceFiles/ui/controls/filter_link_header.style` (45 lines): Style metrics for filter link headers. Target: `crates/fabushi_desktop/src/theme/ui/filter_link_header_style.rs`.
- `Fabushi/SourceFiles/ui/controls/invite_link_buttons.h` (40 lines): Copy / share action buttons for invite links.
- `Fabushi/SourceFiles/ui/controls/invite_link_buttons.cpp` (130 lines, `L20-L75`): Secondary button group with ripple and toast trigger. Target: `crates/fabushi_desktop/src/components/ui/controls/invite_link_buttons.rs` (`InviteLinkButtonsControls`).
- `Fabushi/SourceFiles/ui/controls/invite_link_label.h` (35 lines): Invite link URL pill with click-to-copy.
- `Fabushi/SourceFiles/ui/controls/invite_link_label.cpp` (95 lines, `L20-L60`): Truncated link presentation and hover background. Target: `crates/fabushi_desktop/src/components/ui/controls/invite_link_label.rs` (`InviteLinkLabelControls`).
- `Fabushi/SourceFiles/ui/controls/jump_down_button.h` (37 lines): Scroll to bottom floating action button with unread count.
- `Fabushi/SourceFiles/ui/controls/jump_down_button.cpp` (68 lines, `L27-L35, L48-L58`): Ellipse ripple mask, bottom badge paint (`UnreadBadgeSize::HistoryToDown`, allowDigits = 4). Target: `crates/fabushi_desktop/src/components/ui/controls/jump_down_button.rs` (`JumpDownButtonControls`).
- `Fabushi/SourceFiles/ui/controls/keys_legend.h` (30 lines): Keyboard shortcut hints legend.
- `Fabushi/SourceFiles/ui/controls/keys_legend.cpp` (85 lines, `L15-L50`): Shortcut key tag rendering. Target: `crates/fabushi_desktop/src/components/ui/controls/keys_legend.rs` (`KeysLegendControls`).
- `Fabushi/SourceFiles/ui/controls/labeled_emoji_tabs.h` (55 lines): Emoji / Sticker / GIF tab strip with text badges.
- `Fabushi/SourceFiles/ui/controls/labeled_emoji_tabs.cpp` (220 lines, `L30-L90`): Sliding indicator and tab activation. Target: `crates/fabushi_desktop/src/components/ui/controls/labeled_emoji_tabs.rs` (`LabeledEmojiTabsControls`).
- `Fabushi/SourceFiles/ui/controls/location_picker.h` (50 lines): Map location selection control.
- `Fabushi/SourceFiles/ui/controls/location_picker.cpp` (210 lines, `L30-L95`): Pin crosshairs and coordinate resolution. Target: `crates/fabushi_desktop/src/components/ui/controls/location_picker.rs` (`LocationPickerControls`).
- `Fabushi/SourceFiles/ui/controls/peer_list_dummy.h` (25 lines): Dummy layout stub for peer list placeholders.
- `Fabushi/SourceFiles/ui/controls/peer_list_dummy.cpp` (45 lines, `L10-L35`): Shimmering skeleton rows for contact lists. Target: `crates/fabushi_desktop/src/components/ui/controls/peer_list_dummy.rs` (`PeerListDummyControls`).

- `Fabushi/SourceFiles/ui/controls/popup_selector.h` (45 lines): Floating popup selector for options.
- `Fabushi/SourceFiles/ui/controls/popup_selector.cpp` (160 lines, `L25-L75`): Anchored menu popup with arrow indicator. Target: `crates/fabushi_desktop/src/components/ui/controls/popup_selector.rs` (`PopupSelectorControls`).
- `Fabushi/SourceFiles/ui/controls/round_video_recorder.h` (85 lines): Circular video note camera recorder widget.
- `Fabushi/SourceFiles/ui/controls/round_video_recorder.cpp` (510 lines, `L40-L150`): Camera viewfinder, circular clipping mask, recording progress ring. Target: `crates/fabushi_desktop/src/components/ui/controls/round_video_recorder.rs` (`RoundVideoRecorderControls`).
- `Fabushi/SourceFiles/ui/controls/round_video_recorder_data.h` (35 lines): Data models for video note recording state. Target: `crates/fabushi_desktop/src/components/ui/controls/round_video_recorder_data.rs` (`RoundVideoRecorderDataControls`).
- `Fabushi/SourceFiles/ui/controls/send_as_button.h` (40 lines): Switch send identity button beside composer.
- `Fabushi/SourceFiles/ui/controls/send_as_button.cpp` (71 lines, `L22-L37, L39-L68`): Avatar thumbnail with active cross-fade animation. Target: `crates/fabushi_desktop/src/components/ui/controls/send_as_button.rs` (`SendAsButtonControls`).
- `Fabushi/SourceFiles/ui/controls/send_button.h` (157 lines): `SendButton::Type` (Send, Stop, Schedule, Save, Record, Round, Cancel, Slowmode, EditPrice), `RippleShape`.
- `Fabushi/SourceFiles/ui/controls/send_button.cpp` (713 lines, `L24-L28, L66-L83, L91-L111`): `kWideScale = 5`, `kForbiddenOpacity = 0.5`, slowmode delay timer text (`MM:SS`), voice/round transition icon animations. Target: `crates/fabushi_desktop/src/components/ui/controls/send_button.rs` (`SendButtonControls`).
- `Fabushi/SourceFiles/ui/controls/silent_toggle.h` (52 lines): Channel silent post bell toggle button.
- `Fabushi/SourceFiles/ui/controls/silent_toggle.cpp` (119 lines, `L20-L38, L40-L54, L82-L86`): Checked state toggle, tooltip positioning, broadcast accessibility role. Target: `crates/fabushi_desktop/src/components/ui/controls/silent_toggle.rs` (`SilentToggleControls`).
- `Fabushi/SourceFiles/ui/controls/stars_rating.h` (80 lines): Stars rating interactive widget and popup dialog.
- `Fabushi/SourceFiles/ui/controls/stars_rating.cpp` (552 lines, `L40-L60, L62-L80, L95-L132`): Rating level limits, number abbreviations (<10K decimal, <10M 'K', >=10M 'M'), custom text/shape colors. Target: `crates/fabushi_desktop/src/components/ui/controls/stars_rating.rs` (`StarsRatingControls`).
- `Fabushi/SourceFiles/ui/controls/sub_tabs.h` (45 lines): Nested tab strip component.
- `Fabushi/SourceFiles/ui/controls/sub_tabs.cpp` (175 lines, `L25-L80`): Tab item switching and pill underline animation. Target: `crates/fabushi_desktop/src/components/ui/controls/sub_tabs.rs` (`SubTabsControls`).
- `Fabushi/SourceFiles/ui/controls/subsection_tabs_slider.h` (65 lines): Sliding tabs slider for profile subsections.
- `Fabushi/SourceFiles/ui/controls/subsection_tabs_slider.cpp` (290 lines, `L30-L110`): Smooth slide transitions between subsection tabs. Target: `crates/fabushi_desktop/src/components/ui/controls/subsection_tabs_slider.rs` (`SubsectionTabsSliderControls`).
- `Fabushi/SourceFiles/ui/controls/subsection_tabs_slider_reorder.h` (40 lines): Reorderable tab header strip.
- `Fabushi/SourceFiles/ui/controls/subsection_tabs_slider_reorder.cpp` (180 lines, `L25-L85`): Drag-to-reorder tabs interaction. Target: `crates/fabushi_desktop/src/components/ui/controls/subsection_tabs_slider_reorder.rs` (`SubsectionTabsSliderReorderControls`).
- `Fabushi/SourceFiles/ui/controls/swipe_handler.h` (55 lines): Touch / trackpad horizontal message swipe action handler.
- `Fabushi/SourceFiles/ui/controls/swipe_handler.cpp` (240 lines, `L30-L100`): Reply gesture thresholding, rubber-band resistance curve, haptic tick trigger. Target: `crates/fabushi_desktop/src/components/ui/controls/swipe_handler.rs` (`SwipeHandlerControls`).
- `Fabushi/SourceFiles/ui/controls/swipe_handler_data.h` (45 lines): Data models for swipe coordinates and progress. Target: `crates/fabushi_desktop/src/components/ui/controls/swipe_handler_data.rs` (`SwipeHandlerDataControls`).
- `Fabushi/SourceFiles/ui/controls/tabbed_search.h` (162 lines): `TabbedSearch`, `SearchWithGroups`, `EmojiGroup`.
- `Fabushi/SourceFiles/ui/controls/tabbed_search.cpp` (908 lines, `L31-L33, L90-L95`): `kDebounceTimeout = 400ms`, `kCategoryIconSizeOverride = 22px`, debounced emoji search query producer. Target: `crates/fabushi_desktop/src/components/ui/controls/tabbed_search.rs` (`TabbedSearchControls`).
- `Fabushi/SourceFiles/ui/controls/table_rows.h` (99 lines): Table layout rows for gifting / transactions.
- `Fabushi/SourceFiles/ui/controls/table_rows.cpp` (380 lines, `L30-L110`): Key-value pair alignment, peer item integration, tooltip anchors. Target: `crates/fabushi_desktop/src/components/ui/controls/table_rows.rs` (`TableRowsControls`).
- `Fabushi/SourceFiles/ui/controls/text_copied_toast.h` (42 lines): Animated toast popup when copying chat text.
- `Fabushi/SourceFiles/ui/controls/text_copied_toast.cpp` (185 lines, `L25-L27, L77-L108, L110-L182`): `kExpandDuration = 300ms`, `kExpandWidthShare = 0.6`, cubic ease-out expand, fade-in label, auto-dismiss timer. Target: `crates/fabushi_desktop/src/components/ui/controls/text_copied_toast.rs` (`TextCopiedToastControls`).
- `Fabushi/SourceFiles/ui/controls/title_sub_widget.h` (25 lines): Auxiliary widget slot inside top bar header.
- `Fabushi/SourceFiles/ui/controls/title_sub_widget.cpp` (111 lines, `L20-L65`): Dynamic title bar widget container. Target: `crates/fabushi_desktop/src/components/ui/controls/title_sub_widget.rs` (`TitleSubWidgetControls`).
- `Fabushi/SourceFiles/ui/controls/ton_common.h` (131 lines): TON cryptocurrency UI helpers and wallet badge styles.
- `Fabushi/SourceFiles/ui/controls/ton_common.cpp` (460 lines, `L40-L140`): TON diamond badge formatting, address shortening, nanotons conversions. Target: `crates/fabushi_desktop/src/components/ui/controls/ton_common.rs` (`TonCommonControls`).
- `Fabushi/SourceFiles/ui/controls/ttl_media.h` (54 lines): Self-destructing media countdown overlay.
- `Fabushi/SourceFiles/ui/controls/ttl_media.cpp` (218 lines, `L30-L90`): Pie timer sweep animation over vanishing photos/videos. Target: `crates/fabushi_desktop/src/components/ui/controls/ttl_media.rs` (`TtlMediaControls`).
- `Fabushi/SourceFiles/ui/controls/userpic_button.h` (236 lines): Interactive circular avatar button with edit badge.
- `Fabushi/SourceFiles/ui/controls/userpic_button.cpp` (1338 lines, `L80-L220`): Live camera capture overlay, photo cropping, progress indicator. Target: `crates/fabushi_desktop/src/components/ui/controls/userpic_button.rs` (`UserpicButtonControls`).
- `Fabushi/SourceFiles/ui/controls/warning_tooltip.h` (58 lines): Floating caution tooltip bubble.
- `Fabushi/SourceFiles/ui/controls/warning_tooltip.cpp` (112 lines, `L22-L24, L33-L94`): `kDefaultWarningTooltipDuration = 2000ms`, pointAt anchor alignment, animated show/hide. Target: `crates/fabushi_desktop/src/components/ui/controls/warning_tooltip.rs` (`WarningTooltipControls`).
- `Fabushi/SourceFiles/ui/controls/who_reacted_context_action.h` (184 lines): Detailed message reaction user list dropdown.
- `Fabushi/SourceFiles/ui/controls/who_reacted_context_action.cpp` (1437 lines, `L100-L250`): Reaction emoji tabs, user avatars, custom animation playback. Target: `crates/fabushi_desktop/src/components/ui/controls/who_reacted_context_action.rs` (`WhoReactedContextActionControls`).
- `Fabushi/SourceFiles/ui/controls/window_outdated_bar.h` (20 lines): Deprecated operating system banner.
- `Fabushi/SourceFiles/ui/controls/window_outdated_bar.cpp` (180 lines, `L23-L26, L64-L70, L105-L134`): `kMinimalSkip = 7`, `kSoonSkip = 30`, `kNowSkip = 90`, YYYYMMDD state storage, dismissal suppression. Target: `crates/fabushi_desktop/src/components/ui/controls/window_outdated_bar.rs` (`WindowOutdatedBarControls`).
- `Fabushi/SourceFiles/ui/controls/window_outdated_bar_dummy.cpp` (18 lines): Non-supported platform empty stub. Target: `crates/fabushi_desktop/src/components/ui/controls/window_outdated_bar_dummy.rs` (`WindowOutdatedBarDummyControls`).
- `Fabushi/SourceFiles/ui/controls/window_screen_reader_bar.h` (19 lines): Accessibility screen reader status bar.
- `Fabushi/SourceFiles/ui/controls/window_screen_reader_bar.cpp` (218 lines, `L25-L85`): ARIA announcement banner for visually impaired users. Target: `crates/fabushi_desktop/src/components/ui/controls/window_screen_reader_bar.rs` (`WindowScreenReaderBarControls`).
