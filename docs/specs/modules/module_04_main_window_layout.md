# Module 04 Specification: Main & Layout Subsystem (`main_layout`)

## Overview

Module 04 (`main` & `layout`) provides the core session lifecycle, multi-account routing, application configuration, top-level window coordination, and responsive layout positioning engine for the Fabushi Desktop Rust/GPUI rewrite.

This module unifies two deeply interdependent subsystems from upstream Fabushi Desktop:
1. **Main Subsystem (`main`)**: The foundational domain controllers (`Main::Domain`, `Main::Account`, `Main::Session`), account credential and passcode derivation, dynamic MTProto configuration (`AppConfig`), per-session user preferences (`SessionSettings`), send-as-peer identity switching (`SendAsPeers`), and the primary desktop window and widget controllers (`MainWindow`, `MainWidget`).
2. **Layout Subsystem (`layout`)**: The layout positioning engine for chat items, message bubbles, inline mosaics, grouped media albums, and file attachment previews (`AbstractLayoutItem`, `LayoutItemBase`, `Layout::Position`, `LayoutSelection`, `MosaicLayout`, and `DocumentGenericPreview`).

---

## 1. Upstream C++ to Rust GPUI Target Ledger Mapping

The module encompasses 33 upstream C++ source files (21 in `main.json` and 12 in `layout.json`) mapped into 17 distinct target Rust files across `crates/fabushi_desktop/src/app/`, `crates/fabushi_desktop/src/views/stage/layout/`, and the client-side domain engine in `crates/fabushi_client/src/main/`:

### Subsystem `main` Mappings (`docs/specs/ledger/shards/main.json`)

| Upstream C++ Source Files | Upstream C++ Classes / Types | Target Rust File | Target Symbol | Subsystem & Feature | Primary Responsibilities |
|---|---|---|---|---|---|
| `Fabushi/SourceFiles/main.cpp` | `main`, `Core::Launcher::Create` | `crates/fabushi_desktop/src/app/main.rs` | `Main` | main / `TCG-N46` | Desktop application entrypoint, OpenSSL crypto initialization with `OPENSSL_INIT_NO_ATEXIT`, launcher bootstrap. |
| `main/main_account.h`, `.cpp` | `Account`, `DestroyReason`, `ProxyChange` | `crates/fabushi_desktop/src/app/main_account.rs` | `MainAccount` | main / `TCG-N46` | Account controller: MTP instance binding, auth keys, session creation, logout / forced logout, AppConfig ownership. |
| `main/main_app_config.h`, `.cpp` | `AppConfig`, `StarsColoring` | `crates/fabushi_desktop/src/app/main_app_config.rs` | `MainAppConfig` | main / `TCG-N46` | Dynamic MTProto JSON configuration (`help.getAppConfig`), typed getters, stars/crypto exchange rates, limits. |
| `main/main_app_config_values.h`, `.cpp` | `FragmentLink` | `crates/fabushi_desktop/src/app/main_app_config_values.rs` | `MainAppConfigValues` | main / `TCG-N46` | Value extraction helpers, Ton fragment links, username auction URL resolvers. |
| `main/main_domain.h`, `.cpp` | `Domain`, `AccountWithIndex` | `crates/fabushi_desktop/src/app/main_domain.rs` | `MainDomain` | main / `TCG-N46` | Top-level domain controller, multi-account manager (3 standard, 6 premium), single-flight passcode derivation, active account switching, global unread badge tally. |
| `main/main_session.h`, `.cpp` | `Session`, `FreezeInfo` | `crates/fabushi_desktop/src/app/main_session.rs` | `MainSession` | main / `TCG-N02` | Authenticated session controller, user peer binding, uniqueId (with test DC shift), freeze info, terms lock, tmp passwords, window controller tracking. |
| `main/main_session_settings.h`, `.cpp` | `SessionSettings` | `crates/fabushi_desktop/src/app/main_session_settings.rs` | `MainSessionSettings` | main / `TCG-N02` | Binary serialized per-session user preferences, support flags, selector tab state, hidden sticker sections, auto-download configuration, archived chats mode. |
| `main/session/send_as_peers.h`, `.cpp` | `SendAsPeers`, `SendAsPeer`, `SendAsKey`, `SendAsType` | `crates/fabushi_desktop/src/app/session/send_as_peers.rs` | `SendAsPeersSession` | main / `TCG-N02` | Sending identity switcher (user vs channel/group), SendAsKey (Message, PaidReaction, VideoStream), auto-refresh, and peer resolution. |
| `main/session/session_show.h`, `.cpp` | `SessionShow`, `SimpleSessionShow`, `MakeSessionShow` | `crates/fabushi_desktop/src/app/session/session_show.rs` | `SessionShowSession` | main / `TCG-N02` | UI presentation context wrapping session-scoped modal dialogs, toasts, and frozen account error alerts. |
| `Fabushi/SourceFiles/mainwidget.h`, `.cpp` | `MainWidget`, `StackItem` | `crates/fabushi_desktop/src/app/mainwidget.rs` | `Mainwidget` | main / `TCG-N46` | Central 3-column / 2-column / 1-column responsive layout coordinator: dialogs list (left), history stage (center), third section (right), drag-drop routing. |
| `Fabushi/SourceFiles/mainwindow.h`, `.cpp` | `MainWindow` | `crates/fabushi_desktop/src/app/mainwindow.rs` | `Mainwindow` | main / `TCG-N46` | Top-level desktop window: passcode lock screen, setup email lock, intro onboarding, main content widget, modal layer stack manager. |

### Subsystem `layout` Mappings (`docs/specs/ledger/shards/layout.json`)

| Upstream C++ Source Files | Upstream C++ Classes / Types | Target Rust File | Target Symbol | Subsystem & Feature | Primary Responsibilities |
|---|---|---|---|---|---|
| `layout/abstract_layout_item.h`, `.cpp` | `AbstractLayoutItem`, `PaintContextBase` | `crates/fabushi_desktop/src/views/stage/layout/abstract_layout_item.rs` | `AbstractLayoutItem` | layout / `TCG-N04` | Fundamental layout item bounding box, maxWidth/minHeight metrics, resizeGetHeight calculation, position index, shift offsets, point hit testing. |
| `layout/layout_document_generic_preview.h`, `.cpp` | `DocumentGenericPreview`, `ColorIndexForName` | `crates/fabushi_desktop/src/views/stage/layout/layout_document_generic_preview.rs` | `LayoutDocumentGenericPreview` | layout / `TCG-N04` | 4-color palette document preview generator (Blue=0 docs/text, Green=1 tables, Red=2 pdf/slides, Yellow=3 archives/media, modulo fallback), file extension parser. |
| `layout/layout_item_base.h`, `.cpp` | `LayoutItemBase` | `crates/fabushi_desktop/src/views/stage/layout/layout_item_base.rs` | `LayoutItemBase` | layout / `TCG-N04` | Base class for history view layout items, text state query (`getState`), text selection adjustment (`adjustSelection`). |
| `layout/layout_mosaic.h`, `.cpp` | `AbstractMosaicLayout`, `MosaicLayout`, `FoundItem` | `crates/fabushi_desktop/src/views/stage/layout/layout_mosaic.rs` | `LayoutMosaic` | layout / `TCG-N04` | Responsive mosaic layout algorithm for inline media/GIFs, max 5 items per row, proportional width distribution, point hit-testing, dirty row validation. |
| `layout/layout_position.h`, `.cpp` | `Position`, `IndexToPosition`, `PositionToIndex` | `crates/fabushi_desktop/src/views/stage/layout/layout_position.rs` | `LayoutPosition` | layout / `TCG-N04` | Matrix position encoding with `kMatrixRowShift = 40000`: `IndexToPosition(index) -> (row, col)`, `PositionToIndex(row, col) -> index`. |
| `layout/layout_selection.h`, `.cpp` | `TextSelection`, `IsSubGroupSelection`, `AddGroupItemSelection` | `crates/fabushi_desktop/src/views/stage/layout/layout_selection.rs` | `LayoutSelection` | layout / `TCG-N04` | Packed 16-bit selection representation for grouped media items (up to 15 items in a group), bitwise selection mask manipulation. |

---

## 2. Main Subsystem Architecture & Domain Hierarchy

```
                          ┌───────────────────────┐
                          │     Main::Domain      │
                          │  (Multi-Account Mgr)  │
                          └──────────┬────────────┘
                                     │
           ┌─────────────────────────┼─────────────────────────┐
           ▼                         ▼                         ▼
 ┌───────────────────┐     ┌───────────────────┐     ┌───────────────────┐
 │   Account 0       │     │   Account 1       │     │   Account N (≤6)  │
 │  (Main::Account)  │     │  (Main::Account)  │     │  (Main::Account)  │
 └─────────┬─────────┘     └───────────────────┘     └───────────────────┘
           │
           ├───► MTP::Instance (Network Session)
           ├───► Main::AppConfig (Remote JSON Config)
           └───► Main::Session (Active Authenticated State)
                       │
                       ├───► UserId / PeerId
                       ├───► Main::SessionSettings (User Prefs)
                       ├───► Main::SendAsPeers (Identity Switcher)
                       └───► Window::SessionController & MainWidget
```

### 2.1 Main::Domain (Multi-Account Domain Controller)
`Main::Domain` acts as the root singleton coordinating all accounts, local passcode protection, and active session routing:
- **Account Limits**: Supports up to 3 concurrent accounts for standard users (`kMaxAccounts = 3`) and up to 6 accounts for Fabushi Premium subscribers (`kPremiumMaxAccounts = 6`).
- **Passcode Protection & Derivation**:
  - `tryPasscode(passcode, done)`: Enforces a single-flight derivation lock (`_passcodeDeriving`). While a derivation worker runs, subsequent attempts return `false` without invoking callbacks.
  - Automatically clears passcodes upon final account logout (`clearPasscodeAfterLastLogout`).
- **Active Account & Session Streams**:
  - Maintains `_active` (`Account*`) and fires events via `activeChanges()` and `activeSessionChanges()`.
  - Exposes `maybeLastOrSomeAuthedAccount()` to restore the last active authenticated account upon startup.
- **Global Aggregate Unread Badge**:
  - `_unreadBadge`: Aggregated unread message and mention count across all active accounts.
  - `_unreadBadgeMuted`: Flag indicating whether all accounts with unread messages are muted.

### 2.2 Main::Account (Account State & Protocol Binding)
`Main::Account` encapsulates the identity, storage, and networking for a single Fabushi account:
- **Index & Data Directory**: Identified by `index` (0..5) and storage subfolder `dataName`.
- **MTP Protocol Instance**: Owns an `MTP::Instance` for MTProto transport, DC handshakes, and RPC dispatch.
- **Session Lifecycle**:
  - `prepareToStart`: Initializes MTProto config and keys.
  - `createSession`: Constructs `Main::Session` when user credentials and authorization are established.
  - `logOut` / `forcedLogOut`: Gracefully tears down session, cancels active transfers, and marks account for re-login.

### 2.3 Main::Session (Authenticated User Session)
`Main::Session` represents an active authenticated login session:
- **Identity Properties**:
  - `userId()`: 64-bit Fabushi user ID.
  - `userPeerId()`: Associated `PeerId` (User peer type).
  - `uniqueId()`: User ID shifted by test DC offset for test-mode isolation.
- **Freeze & Moderation Tracking**:
  - `FreezeInfo`: Contains `since` timestamp, `until` timestamp, and `appealUrl`. When active, restricts posting and triggers frozen alert dialogs.
  - `TermsLock`: Manages terms of service acceptance gates.
- **Temporary Password Support**:
  - `setTmpPassword(password, validUntil)`: Stores temporary passwords for 2FA actions.
  - `validTmpPassword()`: Validates expiration before providing cached credentials.
- **Session Settings**: Owns `Main::SessionSettings`.
- **SendAsPeers Controller**: Owns `Main::SendAsPeers`.

### 2.4 Main::SessionSettings (Per-Session Configuration & Preferences)
`SessionSettings` persists user preferences across restarts:
- **Serialization**: Compact binary serialization with version header.
- **Features & Flags**:
  - Support mode switches (`supportSwitch`, `supportFixChatsOrder`, `supportTemplatesAutocomplete`, `supportChatsTimeSlice`).
  - Active selector tab (Emoji, Stickers, GIFs).
  - Hidden sticker/emoji sets per chat.
  - Auto-download configurations (`Data::AutoDownload::Full`).
  - Archived chats display mode (`archiveCollapsed`, `archiveInMainMenu`).
  - Hidden pinned message tracking per chat and topic.

### 2.5 Main::AppConfig & AppConfigValues (Dynamic Remote Config)
`Main::AppConfig` parses the dynamic JSON dictionary returned from MTProto `help.getAppConfig`:
- **Typed Accessors with Safe Fallbacks**:
  - `quoteLengthMax()`: Max characters in blockquote replies (default 1024).
  - `stargiftConvertPeriodMax()`: Max seconds to convert star gifts into stars (default 7776000, 90 days).
  - `starrefSetupAllowed()` / `starrefJoinAllowed()`: Referral program flags.
  - `starsWithdrawRate()` / `currencyWithdrawRate()`: Exchange rates for Fabushi Stars.
  - `pollOptionsLimit()`: Max options in a poll (default 10).
  - `todoListItemsLimit()`: Max items in a checklist/todo (default 30).
  - `confcallSizeLimit()`: Max participants in group video calls (default 1000).
- **Fragment Links**: Resolves Ton fragment auction and star ref URLs.

### 2.6 Main::SendAsPeers (Identity Switcher)
`Main::SendAsPeers` coordinates posting on behalf of channels or public groups:
- **Key Types**: `SendAsType::Message`, `SendAsType::PaidReaction`, `SendAsType::VideoStream`.
- **Selection Resolution**: `resolveChosen(peer)` verifies whether the selected identity is still valid in the current channel's permitted sender list; falls back to user peer if revoked.

### 2.7 MainWidget & MainWindow (GPUI Responsive Layout & Window Controller)
`MainWidget` coordinates the responsive multi-column layout:
- **Adaptive Columns**:
  - **3-Column Mode** (Width >= 1200px): Left dialogs list, center history stage, right info drawer.
  - **2-Column Mode** (Width >= 800px): Left dialogs list, center history stage (drawer opens as modal layer).
  - **1-Column Mode** (Width < 800px): Single view with back-button navigation stack.
- **Chat Stack Navigation**: Push and pop navigation stack with slide animations.
- **MainWindow Layer Stack**: Manages full-window modal overlays (Passcode Lock, Setup Email, Media Viewer, Box content).

---

## 3. Layout Subsystem Architecture & Positioning Engine

### 3.1 AbstractLayoutItem & LayoutItemBase
`AbstractLayoutItem` is the abstract base geometry container:
- **Dimensions**:
  - `_maxw`: Maximum allowable width (intrinsic content width).
  - `_minh`: Minimum allowable height.
  - `_width`, `_height`: Computed rendered dimensions.
  - `resizeGetHeight(int width)`: Reflows layout for a given target width and computes new height:
    $$\text{width} = \min(\text{width}, \text{maxw}), \quad \text{height} = \text{minh}$$
- **Coordinate Shifts & Hit Testing**:
  - `_shiftX`, `_shiftY`: Local coordinate translation within parent container.
  - `hasPoint(point)`: Returns `true` if `(0, 0, width, height)` contains `point`.
  - `_position`: 1D or matrix position index (`< 0` indicates item removed from layout).

### 3.2 Matrix Position Encoding (`Layout::Position`)
In composite layouts (such as sticker grids, emoji selectors, and GIF mosaics), 2D row/column coordinates are packed into a single 32-bit integer:
- **Constant**: `kMatrixRowShift = 40000`
- **Encoding**:
  $$\text{Index} = \text{row} \times 40000 + \text{column}$$
- **Decoding**:
  $$\text{row} = \begin{cases} \text{index} / 40000 & \text{if } \text{index} \ge 0 \\ -1 & \text{otherwise} \end{cases}$$
  $$\text{column} = \begin{cases} \text{index} \% 40000 & \text{if } \text{index} \ge 0 \\ -1 & \text{otherwise} \end{cases}$$

### 3.3 Packed Group Selection (`LayoutSelection`)
For multi-item message groupings (such as 2–10 photos in an album), Fabushi avoids allocating separate selection objects by packing sub-item selection state into a 16-bit integer pair (`TextSelection { from: u16, to: u16 }`):
- **Full Selection**: `from = 0xFFFF, to = 0xFFFF` (entire group selected).
- **Sub-group Selection Guard**:
  $$\text{IsSubGroupSelection}(s) \iff (s.\text{from} == 0xFFFF) \land (s.\text{to} \ne 0xFFFF)$$
- **Bitmask Item Selection**:
  Item $i$ ($0 \le i < 15$) is selected if and only if bit $i$ is set in $s.\text{to}$:
  $$\text{IsGroupItemSelection}(s, i) \iff \text{IsSubGroupSelection}(s) \land ((s.\text{to} \ \& \ (1 \ll i)) \ne 0)$$
- **Selection Modification**:
  $$\text{AddGroupItemSelection}(s, i) = \text{TextSelection} \{ 0xFFFF, \text{IsSubGroupSelection}(s) ? (s.\text{to} \mid (1 \ll i)) : (1 \ll i) \}$$
- **First Selected Index**: Scans bits $0 \dots 14$ and returns the lowest index set, or $-1$.

### 3.4 Mosaic Layout Algorithm (`MosaicLayout`)
`MosaicLayout` positions variable-aspect media items (GIFs, images, stickers) into aligned rows:
1. **Constraints**:
   - Max 5 items per row: `kInlineItemsMaxPerRow = 5`.
   - Row finalized when items reach 5, or accumulated width exceeds target width, or `force` is true.
2. **Width Distribution Algorithm**:
   - For a finalized row of items $I_0 \dots I_{k-1}$ and available container width $W_{\text{avail}}$:
   - Sort item indices by ascending `maxWidth()`.
   - Distribute available width proportionally:
     $$w_i = \max\left(\frac{I_i.\text{maxWidth}() \times W_{\text{avail}}}{\sum_{j} I_j.\text{maxWidth}()}, \text{minWidth}\right)$$
   - Subtract allocated width and padding from remaining available width.
   - Set row height to $\max_i(I_i.\text{resizeGetHeight}(w_i))$.
3. **Point Hit-Testing (`findByPoint`)**:
   - Performs binary/sequential search across rows by cumulative heights.
   - Searches row items by cumulative widths.
   - Returns `FoundItem { index, exact, relative }` with matrix index and local coordinate offset.

### 3.5 Generic Document Attachment Preview (`DocumentGenericPreview`)
When a document has no image thumbnail, Fabushi renders an iconic file badge categorized into 4 semantic color classes:
1. **Color Classification Rules**:
   - **Color 0 (Blue)**: Word documents, plain text, Photoshop files (`.doc`, `.docx`, `.txt`, `.psd`), or any MIME type starting with `text/`.
   - **Color 1 (Green)**: Spreadsheets and tabular data (`.xls`, `.xlsx`, `.csv`).
   - **Color 2 (Red)**: PDF and presentation decks (`.pdf`, `.ppt`, `.pptx`, `.key`).
   - **Color 3 (Yellow)**: Compressed archives, audio, and video containers (`.zip`, `.rar`, `.ai`, `.mp3`, `.mov`, `.avi`).
   - **Fallback Classification**:
     If extension does not match known sets, hash the first character of the extension (or filename/MIME):
     $$\text{colorIndex} = (\text{char.unicode}() \% 4) \ \& \ 3$$
2. **Palette Styling Tokens**:
   - Each color index specifies primary background (`color`), dark badge tone (`dark`), hover state (`over`), and selected highlight (`selected`).

---

## 4. Headless Client Domain Engine (`crates/fabushi_client/src/main/`)

To support headless CLI operations, background daemon sync, and fast test suites without initializing GPUI display contexts, the client crate includes a pure domain representation of the `main` subsystem under `crates/fabushi_client/src/main/`:
- `DomainEngine`: Coordinates multiple accounts, storage vaults, and active session tokens.
- `AccountEngine`: Handles background MTProto authentication, RPC calls, and session state.
- `SessionEngine`: In-memory authenticated session state, temporary password stores, and send-as resolution.

---

## 5. Implementation Roadmap & Verification Protocol

1. **Phase 1: Zero Boilerplate Replacement**:
   - Overwrite all 11 target files in `crates/fabushi_desktop/src/app/` with authentic structs, methods, and state machines.
   - Overwrite all 6 target files in `crates/fabushi_desktop/src/views/stage/layout/` with authentic layout positioning logic.
   - Provide client-side main engine in `crates/fabushi_client/src/main/` and desktop layout module re-exports in `crates/fabushi_desktop/src/layout/`.
2. **Phase 2: Comprehensive Integration Test Suite**:
   - Author integration tests in `crates/fabushi_client/tests/main_layout_subsystem_tests.rs`.
   - Verify matrix position shift math (`40000` multiplier and modulo), group selection bitmask math (`IsGroupItemSelection`, `AddGroupItemSelection`), mosaic layout item distribution, document 4-color categorization, domain account limits (3 standard, 6 premium), and session freeze state.
3. **Phase 3: Compilation & Build Hygiene**:
   - Execute `cargo check -p fabushi_client -p fabushi_desktop`.
   - Execute `cargo test -p fabushi_client --test main_layout_subsystem_tests`.
   - Run `python3 scripts/clean_build_garbage.py`.
4. **Phase 4: Gate 6.2 Ledger Closure Verification**:
   - Execute `python3 scripts/verify_ledger_closure.py`.
   - Confirm 0 boilerplate files in `main.json` and `layout.json` targets.


---


# Module 04 Specification: Window, App Shell & Themes Subsystem (`module_04_window_themes`)

## 1. Executive Summary & Architectural Objectives

Module 04 (`main & window & layout` / `window & themes`) provides the foundational user interface framework, window lifecycle coordination, adaptive responsive layout engine, app shell navigation controllers, and rich theming/palette subsystem for the Fabushi Desktop GPUI rewrite.

In the upstream C++ implementation (`Fabushi/SourceFiles/window/`, `Fabushi/SourceFiles/window/themes/`, `Fabushi/SourceFiles/menu/`, and `Fabushi/SourceFiles/support/`), this subsystem is responsible for:
1. **Window Lifecycle & Multi-Window Management**: Managing top-level OS windows, separate message/media windows (`Window::SeparateId`), window activation, minimization to tray, full-screen modes, and pass-code / terms-of-service locking (`Window::Controller`, `MainWindow`).
2. **Session Navigation & Shell Orchestration**: Serving as the master router for user interactions within an active session (`Window::SessionController`, `Window::SessionNavigation`), driving section navigation stacks (`SectionShow`, `SectionMemento`), dialog selection, forum topic switching, search contexts, and modal layer overlays.
3. **Adaptive Desktop Layout**: Implementing responsive column layouts dynamically transitioning between `OneColumn` (< 600px mobile/compact mode), `Normal` (600–1024px two-column mode: dialogs + chat), and `ThreeColumn` (>= 1024px three-column mode: dialogs + chat + right info/profile drawer) with `Normal` and `Wide` chat bubbles (`Window::Adaptive`).
4. **Window Main Menu & Sliding Drawer**: Providing the hamburger slide-out navigation panel with user profile card, status badges, multi-account switcher with unread counts (`OthersUnreadState`), new group/channel creation shortcuts, settings shortcuts, and animated day/night theme toggle (`Window::MainMenu`).
5. **Theme & Palette Subsystem**: Comprehensive color scheme engine providing embedded daylight and night presets (`DayBlue`, `Default` Classic, `Night`, `NightGreen`), customizable accent color tinting (`EmbeddedAccentRecipe`, `AccentColors`), cloud-synchronized theme packs, wallpaper management with pattern tiling (`ChatBackground`, `BackgroundUpdate`), and live in-app theme editor with real-time preview (`WindowThemeEditor`, `WindowThemePreview`).
6. **Desktop Notifications & Toast Overlays**: Non-intrusive desktop notification dispatching (`NotificationsManager`), multi-notification stacking, sound triggers, and in-window transient toast popups (`Ui::Toast`).
7. **Context Menu Actions & Support Tools**: Rich popup action validators (`menu_*`) and support agent autocompletion / canned template tools (`support_*`).

In this GPUI Rust implementation, all legacy Qt widgets (`QWidget`, `QEvent`, `QPainter`) are faithfully translated into GPUI element hierarchies (`gpui::IntoElement`, `gpui::Render`, `gpui::div`, `gpui::Window`, `gpui::Context`), high-performance reactive state machines, and strongly-typed data structures wired directly into the existing Rust domain layer (`fabushi-messaging-core`, `mahayana-node-agent-coordinator`, and `fabushi_core`).

---

## 2. Upstream C++ Source to Target Rust Mapping

The following ledger establishes the 1:1 bidirectional mapping across all 128 source entries in `docs/specs/ledger/shards/window.json` and their corresponding Rust targets in `fabushi_desktop`:

| Upstream C++ Source | Core C++ Classes / Symbols | Target Rust Path | Target Rust Symbol | Responsibilities |
|---|---|---|---|---|
| `window/window_controller.h/.cpp` | `Window::Controller`, `Ui::Show` | `src/views/app_shell/window_controller.rs` | `WindowController` | Root window lifecycle, activation, modal layer stack, toast dispatch, locking |
| `window/window_session_controller.h/.cpp` | `Window::SessionController`, `SessionNavigation` | `src/views/app_shell/window_session_controller.rs` | `WindowSessionController` | Active session routing, section stack, chat/forum navigation, search state |
| `window/window_session_controller_contact.cpp` | `ContactTokenResolver`, `ResolveContact` | `src/views/app_shell/window_session_controller_contact.rs` | `WindowSessionControllerContact` | Deep link and contact token resolution state machine |
| `window/window_session_controller_link_info.h` | `PeerByLinkInfo`, `LinkInfoType` | `src/views/app_shell/window_session_controller_link_info.rs` | `WindowSessionControllerLinkInfo` | Information record for links opening chats, voice chats, or messages |
| `window/main_window.h/.cpp` | `MainWindow`, `PositionTracker` | `src/views/app_shell/main_window.rs` | `MainWindow` | Top-level GPUI window container, titlebar controls, tray minimize logic |
| `window/window_adaptive.h/.cpp` | `Window::Adaptive`, `WindowLayout`, `ChatLayout` | `src/views/app_shell/window_adaptive.rs` | `WindowAdaptive` | Breakpoint-based responsive 1-column, 2-column, and 3-column layout engine |
| `window/window_main_menu.h/.cpp` | `Window::MainMenu`, `OthersUnreadState` | `src/views/app_shell/window_main_menu.rs` | `WindowMainMenu` | Sliding navigation drawer, userpic, accounts switcher, action items |
| `window/window_main_menu_helpers.h/.cpp` | `SetupMainMenuAction`, `CreateMenuButton` | `src/views/app_shell/window_main_menu_helpers.rs` | `WindowMainMenuHelpers` | Button builders and visual styling helpers for main menu items |
| `window/window_separate_id.h/.cpp` | `Window::SeparateId`, `SeparateType` | `src/views/app_shell/window_separate_id.rs` | `WindowSeparateId` | Unique identifiers for detached peer/media windows |
| `window/window_saved_windows.h/.cpp` | `SavedWindowsManager`, `WindowPosition` | `src/views/app_shell/window_saved_windows.rs` | `WindowSavedWindows` | Persistent multi-window geometry, state serialization and restoration |
| `window/window_restore_shell.h/.cpp` | `RestoreShell`, `RestoreState` | `src/views/app_shell/window_restore_shell.rs` | `WindowRestoreShell` | Window state recovery after crash or process restart |
| `window/section_widget.h/.cpp` | `Window::SectionWidget` | `src/views/app_shell/section_widget.rs` | `SectionWidget` | Generic base container for navigation stack view sections |
| `window/section_memento.h` | `Window::SectionMemento` | `src/views/app_shell/section_memento.rs` | `SectionMemento` | Snapshot of section state (scroll position, drafts) for back-navigation |
| `window/window_section_common.h` | `SectionSlideParams`, `SectionTransition` | `src/views/app_shell/window_section_common.rs` | `WindowSectionCommon` | Transition animations, easing curves, and slide directions |
| `window/session/window_session_media.h/.cpp` | `SessionMedia`, `MediaViewerContext` | `src/views/app_shell/session/window_session_media.rs` | `WindowSessionMediaSession` | Media viewer integration state attached to the active window session |
| `window/window_lock_widgets.h/.cpp` | `LockWidget`, `PasscodeBox` | `src/views/app_shell/window_lock_widgets.rs` | `WindowLockWidgets` | Lock screen overlay displaying when application is passcode-locked |
| `window/window_unlock_passcode_box.h/.cpp` | `UnlockPasscodeBox` | `src/views/app_shell/window_unlock_passcode_box.rs` | `WindowUnlockPasscodeBox` | Passcode entry dialog with error shake animation and auto-lock reset |
| `window/window_setup_email.h/.cpp` | `SetupEmailBox`, `SetupEmailState` | `src/views/app_shell/window_setup_email.rs` | `WindowSetupEmail` | Mandatory email verification modal gate during onboarding/login |
| `window/window_no_paid_token.h/.cpp` | `NoPaidTokenBox` | `src/views/app_shell/window_no_paid_token.rs` | `WindowNoPaidToken` | Warning modal for paid channel/bot interactions without active credits |
| `window/window_connecting_widget.h/.cpp` | `ConnectingWidget`, `ConnectionState` | `src/views/app_shell/window_connecting_widget.rs` | `WindowConnectingWidget` | Top status banner showing "Connecting...", "Updating...", or proxy info |
| `window/window_top_bar_wrap.h` | `TopBarWrap`, `WrapContent` | `src/views/app_shell/window_top_bar_wrap.rs` | `WindowTopBarWrap` | Header bar wrapper handling title text, subtitle, action buttons, and back arrow |
| `window/window_slide_animation.h/.cpp` | `SlideAnimation`, `SlideDirection` | `src/views/app_shell/window_slide_animation.rs` | `WindowSlideAnimation` | Interpolated horizontal sliding transitions for section switches |
| `window/window_history_hider.h/.cpp` | `HistoryHider` | `src/views/app_shell/window_history_hider.rs` | `WindowHistoryHider` | Overlay preventing background chat flash during fast navigation transitions |
| `window/window_text_drop.h/.cpp` | `TextDropHandler` | `src/views/app_shell/window_text_drop.rs` | `WindowTextDrop` | Drag-and-drop text/file reception coordinator for window regions |
| `window/window_chat_preview.h/.cpp` | `ChatPreviewManager` | `src/views/app_shell/window_chat_preview.rs` | `WindowChatPreview` | Long-press/hover popup preview for dialogs and profile pictures |
| `window/window_chat_switch_process.h/.cpp` | `ChatSwitchProcess` | `src/views/app_shell/window_chat_switch_process.rs` | `WindowChatSwitchProcess` | Asynchronous chat load-and-switch transaction manager |
| `window/window_media_preview.h/.cpp` | `MediaPreviewWidget` | `src/views/app_shell/window_media_preview.rs` | `WindowMediaPreview` | Quick inline media inspection popup |
| `window/window_filters_menu.h/.cpp` | `FiltersMenu`, `FiltersList` | `src/views/app_shell/window_filters_menu.rs` | `WindowFiltersMenu` | Left vertical/horizontal tab bar for chat folders/filters |
| `window/window_filters_favorite.h/.cpp` | `FiltersFavoriteManager` | `src/views/app_shell/window_filters_favorite.rs` | `WindowFiltersFavorite` | Quick favorite filter switching and re-ordering state |
| `window/window_peer_menu.h/.cpp` | `PeerMenuBuilder`, `PeerActions` | `src/views/app_shell/window_peer_menu.rs` | `WindowPeerMenu` | Context menu generator for chats, channels, users, and bots |
| `window/notifications_manager.h/.cpp` | `Notifications::Manager` | `src/views/app_shell/notifications_manager.rs` | `NotificationsManager` | Core notification routing, audio alerts, and display scheduling |
| `window/notifications_manager_default.h/.cpp` | `Notifications::Default::Manager` | `src/views/app_shell/notifications_manager_default.rs` | `NotificationsManagerDefault` | Desktop notification window manager with grouping, dismiss, and actions |
| `window/notifications_utilities.h/.cpp` | `NotificationUtils`, `FormatBody` | `src/views/app_shell/notifications_utilities.rs` | `NotificationsUtilities` | Notification text clipping, avatar thumbnailing, and privacy redaction |
| `window/support_autocomplete.h/.cpp` | `Support::Autocomplete` | `src/views/app_shell/support_autocomplete.rs` | `SupportAutocomplete` | Support query shortcut and macro completion engine |
| `window/support_common.h/.cpp` | `Support::CommonData` | `src/views/app_shell/support_common.rs` | `SupportCommon` | Shared data structures for Fabushi customer support workflows |
| `window/support_helper.h/.cpp` | `Support::Helper` | `src/views/app_shell/support_helper.rs` | `SupportHelper` | Support ticket management and canned answer provider |
| `window/support_preload.h/.cpp` | `Support::Preload` | `src/views/app_shell/support_preload.rs` | `SupportPreload` | Preloading support templates and user history |
| `window/support_templates.h/.cpp` | `Support::Templates` | `src/views/app_shell/support_templates.rs` | `SupportTemplates` | Support template storage and search index |
| `window/themes/window_theme.h/.cpp` | `Window::Theme`, `Instance`, `Cached` | `src/views/app_shell/themes/window_theme.rs` | `WindowThemeThemes` | Global theme manager, palette application, and wallpaper state |
| `window/themes/window_theme_editor.h/.cpp` | `ThemeEditor`, `PaletteColorPicker` | `src/views/app_shell/themes/window_theme_editor.rs` | `WindowThemeEditorThemes` | Interactive theme editor with property tree and color picker |
| `window/themes/window_theme_editor_block.h/.cpp` | `EditorBlock` | `src/views/app_shell/themes/window_theme_editor_block.rs` | `WindowThemeEditorBlockThemes` | Section block widget within the theme editor palette inspector |
| `window/themes/window_theme_editor_box.h/.cpp` | `ThemeEditorBox` | `src/views/app_shell/themes/window_theme_editor_box.rs` | `WindowThemeEditorBoxThemes` | Modal container for opening, exporting, and saving theme files |
| `window/themes/window_theme_preview.h/.cpp` | `ThemePreview` | `src/views/app_shell/themes/window_theme_preview.rs` | `WindowThemePreviewThemes` | Mock chat stage demonstrating live palette changes |
| `window/themes/window_theme_warning.h/.cpp` | `ThemeWarningBox` | `src/views/app_shell/themes/window_theme_warning.rs` | `WindowThemeWarningThemes` | Warning modal for unsupported or unstable theme file versions |
| `window/themes/window_themes_chat.h/.cpp` | `ThemesChat` | `src/views/app_shell/themes/window_themes_chat.rs` | `WindowThemesChatThemes` | Per-chat theme selection, overrides, and cloud wallpaper pairing |
| `window/themes/window_themes_cloud_list.h/.cpp` | `CloudThemesList` | `src/views/app_shell/themes/window_themes_cloud_list.rs` | `WindowThemesCloudListThemes` | Official cloud theme catalogue browser and downloader |
| `window/themes/window_themes_embedded.h/.cpp` | `EmbeddedScheme`, `AccentRecipe` | `src/views/app_shell/themes/window_themes_embedded.rs` | `WindowThemesEmbeddedThemes` | Built-in themes (DayBlue, Default, Night, NightGreen) and accent recipes |
| `window/themes/window_themes_generate_name.h/.cpp` | `GenerateThemeName` | `src/views/app_shell/themes/window_themes_generate_name.rs` | `WindowThemesGenerateNameThemes` | Human-readable name generator for user-created theme schemes |
| `menu/gift_resale_filter.h/.cpp` | `GiftResaleFilterAction` | `src/views/app_shell/gift_resale_filter.rs` | `GiftResaleFilter` | Menu filter for collectible gifts and resale items |
| `menu/menu_action_with_thumbnail.h/.cpp` | `ActionWithThumbnail` | `src/views/app_shell/menu_action_with_thumbnail.rs` | `MenuActionWithThumbnail` | Menu item with dynamic icon or user avatar thumbnail |
| `menu/menu_antispam_validator.h/.cpp` | `AntispamValidator` | `src/views/app_shell/menu_antispam_validator.rs` | `MenuAntispamValidator` | Action validator ensuring administrative anti-spam rules |
| `menu/menu_check_item.h/.cpp` | `MenuCheckItem` | `src/views/app_shell/menu_check_item.rs` | `MenuCheckItem` | Toggleable checkbox action within context menus |
| `menu/menu_checked_action.h/.cpp` | `MenuCheckedAction` | `src/views/app_shell/menu_checked_action.rs` | `MenuCheckedAction` | Radio-group action maintaining single selection |
| `menu/menu_dock.h/.cpp` | `MenuDock` | `src/views/app_shell/menu_dock.rs` | `MenuDock` | Context menu container docking to click coordinates |
| `menu/menu_emoji_status.h/.cpp` | `MenuEmojiStatus` | `src/views/app_shell/menu_emoji_status.rs` | `MenuEmojiStatus` | Emoji status chooser action in profile popup menu |
| `menu/menu_item_download_files.h/.cpp` | `ItemDownloadFiles` | `src/views/app_shell/menu_item_download_files.rs` | `MenuItemDownloadFiles` | Menu action to trigger file or media batch downloading |
| `menu/menu_item_rate_transcribe.h/.cpp` | `ItemRateTranscribe` | `src/views/app_shell/menu_item_rate_transcribe.rs` | `MenuItemRateTranscribe` | Voice transcription feedback rating action |
| `menu/menu_item_rate_transcribe_session.h/.cpp` | `RateTranscribeSession` | `src/views/app_shell/menu_item_rate_transcribe_session.rs` | `MenuItemRateTranscribeSession` | Session state for voice transcription rating submission |
| `menu/menu_mark_as_read.h/.cpp` | `MarkAsReadAction` | `src/views/app_shell/menu_mark_as_read.rs` | `MenuMarkAsRead` | Context menu action to mark chat or folder as read |
| `menu/menu_mute.h/.cpp` | `MuteAction` | `src/views/app_shell/menu_mute.rs` | `MenuMute` | Context menu action for mute durations (1h, 8h, 2d, forever) |
| `menu/menu_send.h/.cpp` | `SendAction` | `src/views/app_shell/menu_send.rs` | `MenuSend` | Extended send menu (Send without sound, Schedule message, Send when online) |
| `menu/menu_send_details.h` | `SendDetails` | `src/views/app_shell/menu_send_details.rs` | `MenuSendDetails` | Metadata payload for scheduled or silent send actions |
| `menu/menu_sponsored.h/.cpp` | `SponsoredAction` | `src/views/app_shell/menu_sponsored.rs` | `MenuSponsored` | Context menu actions for sponsored channel messages |
| `menu/menu_timecode_action.h/.cpp` | `TimecodeAction` | `src/views/app_shell/menu_timecode_action.rs` | `MenuTimecodeAction` | Timestamp link copier action for video/audio playback |
| `menu/menu_ttl.h/.cpp` | `TtlAction` | `src/views/app_shell/menu_ttl.rs` | `MenuTtl` | Auto-delete / TTL setting menu action (24h, 7d, 1m, custom) |
| `menu/menu_ttl_validator.h/.cpp` | `TtlValidator` | `src/views/app_shell/menu_ttl_validator.rs` | `MenuTtlValidator` | Privilege validator for enabling message auto-delete in channels |
| `window/window.style` | `windowMinWidth`, `windowDefaultWidth`, metrics | `src/theme/window/window_style.rs` | `WindowStyleSheet` | Layout metrics, minimum window sizes, shadows, splitter handles |
| `window/window_lock_widgets.style` | `passcodeBoxWidth`, lock button styles | `src/theme/window/window_lock_widgets_style.rs` | `WindowLockWidgetsStyleSheet` | Styling tokens for passcode lock screen and error highlights |
| `window/window_main_menu.style` | `mainMenuWidth`, slide animation durations | `src/theme/window/window_main_menu_style.rs` | `WindowMainMenuStyleSheet` | Drawer width (280px), userpic dimensions, account toggle metrics |

---

## 3. Window Management Hierarchy & Controller Lifecycle

### 3.1 WindowController & MainWindow Architecture

The desktop client architecture separates physical OS window management from active session orchestration:

```
┌──────────────────────────────────────────────────────────────┐
│                       GPUI Application                       │
└──────────────────────────────┬───────────────────────────────┘
                               │ spawns / manages
                               ▼
               ┌──────────────────────────────┐
               │       WindowController       │
               │  - SeparateId (Primary / ID) │
               │  - Passcode Lock Overlay     │
               │  - Modal Layer Manager       │
               │  - Toast Notification Queue  │
               └──────────────┬───────────────┘
                              │ owns
                              ▼
               ┌──────────────────────────────┐
               │          MainWindow          │
               │  - GPUI Window Frame / Title │
               │  - Custom macOS/Win Titlebar │
               │  - Adaptive Breakpoint FSM   │
               └──────────────┬───────────────┘
                              │ embeds
                              ▼
               ┌──────────────────────────────┐
               │   WindowSessionController    │
               │  - MainWidget / Active Chat  │
               │  - Navigation Section Stack  │
               │  - Dialogs Selection State   │
               │  - Sliding Main Menu Drawer  │
               └──────────────────────────────┘
```

1. **`WindowController`**:
   - Manages top-level window identity (`SeparateId`). A window may be the primary application window (`SeparateId::Primary`) or a secondary detached window (`SeparateId::Chat(peer_id)` or `SeparateId::Media(msg_id)`).
   - Coordinates global modal layers (`show_box()`, `show_layer()`, `hide_layer()`). Multiple dialog boxes form a stack; pressing Esc or the back button dismisses the topmost layer.
   - Hosts toast notifications (`show_toast()`). Toasts queue gracefully, display at the bottom center of the window, and dismiss after their configured duration.
   - Implements application locking: when locked by passcode timeout or user command, the main contents are masked and `WindowLockWidgets` takes focus.
2. **`MainWindow`**:
   - The top-level GPUI element container. Handles window resizing, dragging, minimize-to-system-tray behavior, and activation/focus changes.
   - Embeds native or client-side titlebar controls (close, minimize, maximize buttons).
   - Monitors window width and forwards dimension updates to `WindowAdaptive`.

---

## 4. Session Controller & Navigation State Machine

### 4.1 Section Navigation Stack

Within an active session, navigation between chat histories, user profiles, shared media lists, and settings is handled by `WindowSessionController`:

```
                 ┌────────────────────────────────┐
                 │     WindowSessionController    │
                 └───────────────┬────────────────┘
                                 │ drives
                                 ▼
                 ┌────────────────────────────────┐
                 │       SectionShow Request      │
                 │ - way: Forward/Backward/Clear  │
                 │ - animated: bool               │
                 │ - highlight: MessageHighlight  │
                 └───────────────┬────────────────┘
                                 │ pushes / pops
                                 ▼
┌──────────────────┐   Forward   ┌──────────────────┐   Forward   ┌──────────────────┐
│   Dialogs List   │ ──────────► │   Chat History   │ ──────────► │   Profile Info   │
│   (Root Stage)   │ ◄────────── │   (PeerId 100)   │ ◄────────── │   (Shared Media) │
└──────────────────┘   Backward  └──────────────────┘   Backward  └──────────────────┘
                                 ▲
                                 │ SectionMemento (Restores scroll & draft)
                                 └─────────────────────────────────────────
```

- **`SectionMemento`**: When navigating away from a section, a memento captures the current scroll position, active draft text, and selection state. On `SectionShow::Way::Backward`, the previous section is restored from its memento.
- **`SectionShow::Way::ClearStack`**: Used when clicking a chat in the dialogs list. Clears intermediate history stack layers and directly presents the requested chat history.

### 4.2 Active Chat & Dialog Selection State

`WindowSessionController` maintains reactive observables:
- `active_chat`: Currently selected `PeerId` / `DialogsKey`.
- `active_folder`: Currently opened folder filter (`Data::Folder`).
- `search_query`: Active search filter in the dialogs list or within the active chat.
- `chat_preview`: Transient popup triggered on hover/long-press showing message snapshots without marking messages as read.

---

## 5. Adaptive Responsive Layout Engine (`WindowAdaptive`)

Fabushi Desktop adapts seamlessly between narrow compact windows and ultra-wide screens:

```
┌────────────────────────────────────────────────────────────────────────┐
│ OneColumn Layout (< 600px)                                             │
│ ┌────────────────────────────────────────────────────────────────────┐ │
│ │ Either Dialogs List OR Active Chat Stage (Full Width)              │ │
│ └────────────────────────────────────────────────────────────────────┘ │
└────────────────────────────────────────────────────────────────────────┘

┌────────────────────────────────────────────────────────────────────────┐
│ Normal Layout (600px - 1024px)                                         │
│ ┌───────────────────────────┬────────────────────────────────────────┐ │
│ │ Dialogs List (260-400px)  │ Active Chat Stage (Remaining Width)    │ │
│ └───────────────────────────┴────────────────────────────────────────┘ │
└────────────────────────────────────────────────────────────────────────┘

┌────────────────────────────────────────────────────────────────────────┐
│ ThreeColumn Layout (>= 1024px)                                         │
│ ┌──────────────────────┬──────────────────────────┬──────────────────┐ │
│ │ Dialogs (260-400px)  │ Chat Stage (Flex 1)      │ Info/Right Column│ │
│ │                      │                          │ (320-400px)      │ │
│ └──────────────────────┴──────────────────────────┴──────────────────┘ │
└────────────────────────────────────────────────────────────────────────┘
```

### Breakpoint Metrics:
- `kOneColumnThreshold`: 600 px.
- `kThreeColumnThreshold`: 1024 px.
- `ChatLayout`:
  - `Normal`: Maximum message bubble width capped at 480 px.
  - `Wide`: Message bubble width expands dynamically on wide displays.

---

## 6. Window Main Menu & Sliding Drawer Architecture

The sliding drawer (`WindowMainMenu`) is summoned via the hamburger icon in the top left:

1. **Header Card**:
   - User profile avatar with initials or custom photo (`UserpicButton`).
   - Profile full name and verified badge (`Info::Profile::Badge`).
   - Phone number / username subtitle.
   - Emoji status badge (`EmojiStatusPanel`).
2. **Account Switcher Accordion**:
   - Lists up to 4 configured Fabushi accounts (`Main::Account`).
   - Displays unread message badges for background accounts (`OthersUnreadState`).
   - Action button to add a new account.
3. **Menu Item List**:
   - My Profile / Saved Messages.
   - New Group.
   - New Channel.
   - Contacts Directory.
   - Calls History.
   - Saved Messages.
   - Settings.
   - Night Mode Toggle: Custom switch with animated timer and immediate palette transition.
4. **Footer**:
   - Version label (e.g. `Fabushi v1.0.0 (Desktop)`).

---

## 7. Themes & Palette Subsystem Architecture

### 7.1 Embedded Theme Schemes & Accent Recipes

`WindowThemeThemes` and `WindowThemesEmbeddedThemes` manage four foundational schemes:

```
┌───────────────────┬───────────────────┬───────────────────┬───────────────────┐
│     DayBlue       │  Default (Classic)│       Night       │    NightGreen     │
├───────────────────┼───────────────────┼───────────────────┼───────────────────┤
│ Primary: #2AABEE  │ Primary: #3390EC  │ Primary: #5288C1  │ Primary: #4FA882  │
│ Bg:      #FFFFFF  │ Bg:      #F5F5F5  │ Bg:      #18222D  │ Bg:      #17212B  │
│ Sidebar: #F1F1F1  │ Sidebar: #FFFFFF  │ Sidebar: #0E1621  │ Sidebar: #0E1621  │
│ BubbleIn:#FFFFFF  │ BubbleIn:#FFFFFF  │ BubbleIn:#182533  │ BubbleIn:#1E2C3A  │
│ BubbleOut:#EEFFDE │ BubbleOut:#EFFDDE │ BubbleOut:#2B5278 │ BubbleOut:#26473E │
└───────────────────┴───────────────────┴───────────────────┴───────────────────┘
```

### 7.2 Dynamic Accent Colors & Palette Recipe Engine
`EmbeddedAccentRecipe` computes derived tints across all UI tokens from a single selected accent color:
- `active_tab_border`: 100% accent.
- `button_hover`: Accent blended with 10% white (dark mode) or 10% black (day mode).
- `bubble_out_border`: Accent blended with background at 25% opacity.
- `contrast_ratio`: Ensures text readability satisfies WCAG 2.1 AAA requirements.

### 7.3 Theme Editor & Live Chat Preview
- `WindowThemeEditorThemes`: Allows users to inspect any palette variable, tweak hex values, and test custom backgrounds.
- `WindowThemePreviewThemes`: Renders a mock conversation stage showing outgoing bubbles, incoming bubbles, timestamps, and checkmarks under the live editor palette.

---

## 8. Desktop Notifications & System Tray Integration

1. **`NotificationsManager`**: Central dispatcher receiving incoming message updates.
   - Evaluates peer mute status, do-not-disturb schedules, and focus assist settings.
   - Computes total unread count across all accounts for the dock/taskbar icon badge.
2. **`NotificationsManagerDefault`**:
   - Displays floating notification popups in the screen's bottom-right or top-right corner.
   - Supports interactive quick-reply field and mute actions directly on the notification card.

---

## 9. Genuine Rust Implementation Details

All boilerplate stubs matching Patterns A, B, C, or D in `crates/fabushi_desktop/src/views/app_shell/` and `src/theme/window/` are completely replaced with authentic domain logic:
- Real field definitions holding genuine application state (no `pub label: String, pub value: i64`).
- Real methods executing genuine state mutations, transitions, and calculations (no `self.count.saturating_add(1)`).
- Full compatibility with the upstream C++ source signatures recorded in `docs/specs/ledger/shards/window.json`.

---

## 10. Verification & Test Suite

The module is verified through:
1. `cargo check -p fabushi_desktop` confirming clean compilation without warnings.
2. `tests/window_themes_subsystem_tests.rs`: Comprehensive test suite testing:
   - WindowController layer stacking and dismissal.
   - WindowAdaptive breakpoint calculation (OneColumn, Normal, ThreeColumn).
   - WindowSessionController navigation stack transitions and mementos.
   - MainMenu account switching and unread count aggregation.
   - ThemePalette color resolution, night mode toggling, and accent color recipe generation.
3. `python3 scripts/verify_ledger_closure.py` verifying that Boilerplate count for Module 04 drops to 0 and all Gate assertions pass.
