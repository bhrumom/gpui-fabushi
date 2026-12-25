# Subsystem Shard: `core`

**Total Source Files**: 276  
**Total Source Lines**: 104,319  
**Primary Feature IDs**: CAP-06, TCG-N02, TCG-N09, TCG-N11  
**JSON Shard Path**: `docs/specs/ledger/shards/core.json`  

## Component Inventory & Parity Mapping

| Source Path | Feature ID | Target Symbol | Target Rust / GPUI Path | Lines | Test ID |
|---|---|---|---|---|---|
| `Fabushi/SourceFiles/AGENTS.md` | `TCG-N02` | `AgentsDoc` | `crates/fabushi_core/docs/AGENTS_doc.rs` | 394 | `tests/test_tcg_n02_AGENTS.rs` |
| `Fabushi/SourceFiles/_other/packer.cpp` | `TCG-N02` | `Packer` | `crates/fabushi_core/src/core/packer.rs` | 1085 | `tests/test_tcg_n02_packer.rs` |
| `Fabushi/SourceFiles/_other/packer.h` | `TCG-N02` | `Packer` | `crates/fabushi_core/src/core/packer.rs` | 42 | `tests/test_tcg_n02_packer.rs` |
| `Fabushi/SourceFiles/_other/startup_task_win.cpp` | `TCG-N02` | `StartupTaskWin` | `crates/fabushi_core/src/core/startup_task_win.rs` | 55 | `tests/test_tcg_n02_startup_task_win.rs` |
| `Fabushi/SourceFiles/_other/updater.h` | `TCG-N02` | `Updater` | `crates/fabushi_core/src/core/updater.rs` | 49 | `tests/test_tcg_n02_updater.rs` |
| `Fabushi/SourceFiles/_other/updater_linux.cpp` | `TCG-N02` | `UpdaterLinux` | `crates/fabushi_core/src/core/updater_linux.rs` | 548 | `tests/test_tcg_n02_updater_linux.rs` |
| `Fabushi/SourceFiles/_other/updater_osx.m` | `TCG-N02` | `UpdaterOsx` | `crates/fabushi_core/src/core/updater_osx.rs` | 285 | `tests/test_tcg_n02_updater_osx.rs` |
| `Fabushi/SourceFiles/_other/updater_win.cpp` | `TCG-N02` | `UpdaterWin` | `crates/fabushi_core/src/core/updater_win.rs` | 756 | `tests/test_tcg_n02_updater_win.rs` |
| `Fabushi/SourceFiles/_other/zxcvbn_translit.cpp` | `TCG-N02` | `ZxcvbnTranslit` | `crates/fabushi_core/src/core/zxcvbn_translit.rs` | 156 | `tests/test_tcg_n02_zxcvbn_translit.rs` |
| `Fabushi/SourceFiles/apiwrap.cpp` | `TCG-N02` | `Apiwrap` | `crates/fabushi_core/src/core/apiwrap.rs` | 5941 | `tests/test_tcg_n02_apiwrap.rs` |
| `Fabushi/SourceFiles/apiwrap.h` | `TCG-N02` | `Apiwrap` | `crates/fabushi_core/src/core/apiwrap.rs` | 883 | `tests/test_tcg_n02_apiwrap.rs` |
| `Fabushi/SourceFiles/codegen/scheme/codegen_scheme.py` | `TCG-N02` | `CodegenSchemeSchemePyAsset` | `crates/fabushi_core/assets/codegen_scheme_py.rs` | 100 | `tests/test_tcg_n02_codegen_scheme.rs` |
| `Fabushi/SourceFiles/config.h` | `TCG-N02` | `Config` | `crates/fabushi_core/src/core/config.rs` | 97 | `tests/test_tcg_n02_config.rs` |
| `Fabushi/SourceFiles/core/application.cpp` | `TCG-N02` | `Application` | `crates/fabushi_core/src/core/application.rs` | 2185 | `tests/test_tcg_n02_application.rs` |
| `Fabushi/SourceFiles/core/application.h` | `TCG-N02` | `Application` | `crates/fabushi_core/src/core/application.rs` | 517 | `tests/test_tcg_n02_application.rs` |
| `Fabushi/SourceFiles/core/bank_card_click_handler.cpp` | `TCG-N02` | `BankCardClickHandler` | `crates/fabushi_core/src/core/bank_card_click_handler.rs` | 279 | `tests/test_tcg_n02_bank_card_click_handler.rs` |
| `Fabushi/SourceFiles/core/bank_card_click_handler.h` | `TCG-N02` | `BankCardClickHandler` | `crates/fabushi_core/src/core/bank_card_click_handler.rs` | 30 | `tests/test_tcg_n02_bank_card_click_handler.rs` |
| `Fabushi/SourceFiles/core/base_integration.cpp` | `TCG-N02` | `BaseIntegration` | `crates/fabushi_core/src/core/base_integration.rs` | 47 | `tests/test_tcg_n02_base_integration.rs` |
| `Fabushi/SourceFiles/core/base_integration.h` | `TCG-N02` | `BaseIntegration` | `crates/fabushi_core/src/core/base_integration.rs` | 29 | `tests/test_tcg_n02_base_integration.rs` |
| `Fabushi/SourceFiles/core/cached_webview_availability.h` | `TCG-N34` | `CachedWebviewAvailability` | `crates/fabushi_core/src/core/cached_webview_availability.rs` | 19 | `tests/test_tcg_n34_cached_webview_availability.rs` |
| `Fabushi/SourceFiles/core/changelogs.cpp` | `TCG-N02` | `Changelogs` | `crates/fabushi_core/src/core/changelogs.rs` | 170 | `tests/test_tcg_n02_changelogs.rs` |
| `Fabushi/SourceFiles/core/changelogs.h` | `TCG-N02` | `Changelogs` | `crates/fabushi_core/src/core/changelogs.rs` | 42 | `tests/test_tcg_n02_changelogs.rs` |
| `Fabushi/SourceFiles/core/click_handler_types.cpp` | `TCG-N02` | `ClickHandlerTypes` | `crates/fabushi_core/src/core/click_handler_types.rs` | 954 | `tests/test_tcg_n02_click_handler_types.rs` |
| `Fabushi/SourceFiles/core/click_handler_types.h` | `TCG-N02` | `ClickHandlerTypes` | `crates/fabushi_core/src/core/click_handler_types.rs` | 280 | `tests/test_tcg_n02_click_handler_types.rs` |
| `Fabushi/SourceFiles/core/core_cloud_password.cpp` | `TCG-N02` | `CoreCloudPassword` | `crates/fabushi_core/src/core/core_cloud_password.rs` | 358 | `tests/test_tcg_n02_core_cloud_password.rs` |
| `Fabushi/SourceFiles/core/core_cloud_password.h` | `TCG-N02` | `CoreCloudPassword` | `crates/fabushi_core/src/core/core_cloud_password.rs` | 145 | `tests/test_tcg_n02_core_cloud_password.rs` |
| `Fabushi/SourceFiles/core/core_screenshot_protection.cpp` | `TCG-N02` | `CoreScreenshotProtection` | `crates/fabushi_core/src/core/core_screenshot_protection.rs` | 107 | `tests/test_tcg_n02_core_screenshot_protection.rs` |
| `Fabushi/SourceFiles/core/core_screenshot_protection.h` | `TCG-N02` | `CoreScreenshotProtection` | `crates/fabushi_core/src/core/core_screenshot_protection.rs` | 58 | `tests/test_tcg_n02_core_screenshot_protection.rs` |
| `Fabushi/SourceFiles/core/core_settings.cpp` | `TCG-N02` | `CoreSettings` | `crates/fabushi_core/src/core/core_settings.rs` | 2010 | `tests/test_tcg_n02_core_settings.rs` |
| `Fabushi/SourceFiles/core/core_settings.h` | `TCG-N02` | `CoreSettings` | `crates/fabushi_core/src/core/core_settings.rs` | 1234 | `tests/test_tcg_n02_core_settings.rs` |
| `Fabushi/SourceFiles/core/core_settings_proxy.cpp` | `TCG-N35` | `CoreSettingsProxy` | `crates/fabushi_core/src/core/core_settings_proxy.rs` | 427 | `tests/test_tcg_n35_core_settings_proxy.rs` |
| `Fabushi/SourceFiles/core/core_settings_proxy.h` | `TCG-N35` | `CoreSettingsProxy` | `crates/fabushi_core/src/core/core_settings_proxy.rs` | 91 | `tests/test_tcg_n35_core_settings_proxy.rs` |
| `Fabushi/SourceFiles/core/crash_report_window.cpp` | `TCG-N02` | `CrashReportWindow` | `crates/fabushi_core/src/core/crash_report_window.rs` | 1248 | `tests/test_tcg_n02_crash_report_window.rs` |
| `Fabushi/SourceFiles/core/crash_report_window.h` | `TCG-N02` | `CrashReportWindow` | `crates/fabushi_core/src/core/crash_report_window.rs` | 214 | `tests/test_tcg_n02_crash_report_window.rs` |
| `Fabushi/SourceFiles/core/crash_reports.cpp` | `TCG-N02` | `CrashReports` | `crates/fabushi_core/src/core/crash_reports.rs` | 616 | `tests/test_tcg_n02_crash_reports.rs` |
| `Fabushi/SourceFiles/core/crash_reports.h` | `TCG-N02` | `CrashReports` | `crates/fabushi_core/src/core/crash_reports.rs` | 55 | `tests/test_tcg_n02_crash_reports.rs` |
| `Fabushi/SourceFiles/core/credits_amount.h` | `TCG-N02` | `CreditsAmount` | `crates/fabushi_core/src/core/credits_amount.rs` | 185 | `tests/test_tcg_n02_credits_amount.rs` |
| `Fabushi/SourceFiles/core/current_geo_location.cpp` | `TCG-N41` | `CurrentGeoLocation` | `crates/fabushi_core/src/core/current_geo_location.rs` | 243 | `tests/test_tcg_n41_current_geo_location.rs` |
| `Fabushi/SourceFiles/core/current_geo_location.h` | `TCG-N41` | `CurrentGeoLocation` | `crates/fabushi_core/src/core/current_geo_location.rs` | 60 | `tests/test_tcg_n41_current_geo_location.rs` |
| `Fabushi/SourceFiles/core/deadlock_detector.h` | `TCG-N02` | `DeadlockDetector` | `crates/fabushi_core/src/core/deadlock_detector.rs` | 83 | `tests/test_tcg_n02_deadlock_detector.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_chats.cpp` | `TCG-N11` | `DeepLinksChatsDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_chats.rs` | 50 | `tests/test_tcg_n11_deep_links_chats.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_chats.h` | `TCG-N11` | `DeepLinksChatsDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_chats.rs` | 16 | `tests/test_tcg_n11_deep_links_chats.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_contacts.cpp` | `TCG-N02` | `DeepLinksContactsDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_contacts.rs` | 67 | `tests/test_tcg_n02_deep_links_contacts.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_contacts.h` | `TCG-N02` | `DeepLinksContactsDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_contacts.rs` | 16 | `tests/test_tcg_n02_deep_links_contacts.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_new.cpp` | `TCG-N02` | `DeepLinksNewDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_new.rs` | 139 | `tests/test_tcg_n02_deep_links_new.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_new.h` | `TCG-N02` | `DeepLinksNewDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_new.rs` | 16 | `tests/test_tcg_n02_deep_links_new.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_router.cpp` | `TCG-N02` | `DeepLinksRouterDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_router.rs` | 204 | `tests/test_tcg_n02_deep_links_router.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_router.h` | `TCG-N02` | `DeepLinksRouterDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_router.rs` | 52 | `tests/test_tcg_n02_deep_links_router.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_settings.cpp` | `TCG-N02` | `DeepLinksSettingsDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_settings.rs` | 2179 | `tests/test_tcg_n02_deep_links_settings.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_settings.h` | `TCG-N02` | `DeepLinksSettingsDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_settings.rs` | 22 | `tests/test_tcg_n02_deep_links_settings.rs` |
| `Fabushi/SourceFiles/core/deep_links/deep_links_types.h` | `TCG-N02` | `DeepLinksTypesDeepLinks` | `crates/fabushi_core/src/core/deep_links/deep_links_types.rs` | 65 | `tests/test_tcg_n02_deep_links_types.rs` |
| `Fabushi/SourceFiles/core/external_control.cpp` | `TCG-N02` | `ExternalControl` | `crates/fabushi_core/src/core/external_control.rs` | 638 | `tests/test_tcg_n02_external_control.rs` |
| `Fabushi/SourceFiles/core/external_control.h` | `TCG-N02` | `ExternalControl` | `crates/fabushi_core/src/core/external_control.rs` | 14 | `tests/test_tcg_n02_external_control.rs` |
| `Fabushi/SourceFiles/core/file_location.cpp` | `TCG-N41` | `FileLocation` | `crates/fabushi_core/src/core/file_location.rs` | 133 | `tests/test_tcg_n41_file_location.rs` |
| `Fabushi/SourceFiles/core/file_location.h` | `TCG-N41` | `FileLocation` | `crates/fabushi_core/src/core/file_location.rs` | 77 | `tests/test_tcg_n41_file_location.rs` |
| `Fabushi/SourceFiles/core/file_utilities.cpp` | `TCG-N02` | `FileUtilities` | `crates/fabushi_core/src/core/file_utilities.rs` | 433 | `tests/test_tcg_n02_file_utilities.rs` |
| `Fabushi/SourceFiles/core/file_utilities.h` | `TCG-N02` | `FileUtilities` | `crates/fabushi_core/src/core/file_utilities.rs` | 125 | `tests/test_tcg_n02_file_utilities.rs` |
| `Fabushi/SourceFiles/core/launcher.cpp` | `TCG-N02` | `Launcher` | `crates/fabushi_core/src/core/launcher.rs` | 686 | `tests/test_tcg_n02_launcher.rs` |
| `Fabushi/SourceFiles/core/launcher.h` | `TCG-N02` | `Launcher` | `crates/fabushi_core/src/core/launcher.rs` | 96 | `tests/test_tcg_n02_launcher.rs` |
| `Fabushi/SourceFiles/core/local_url_handlers.cpp` | `TCG-N02` | `LocalUrlHandlers` | `crates/fabushi_core/src/core/local_url_handlers.rs` | 2407 | `tests/test_tcg_n02_local_url_handlers.rs` |
| `Fabushi/SourceFiles/core/local_url_handlers.h` | `TCG-N02` | `LocalUrlHandlers` | `crates/fabushi_core/src/core/local_url_handlers.rs` | 62 | `tests/test_tcg_n02_local_url_handlers.rs` |
| `Fabushi/SourceFiles/core/mime_type.cpp` | `TCG-N02` | `MimeType` | `crates/fabushi_core/src/core/mime_type.rs` | 370 | `tests/test_tcg_n02_mime_type.rs` |
| `Fabushi/SourceFiles/core/mime_type.h` | `TCG-N02` | `MimeType` | `crates/fabushi_core/src/core/mime_type.rs` | 90 | `tests/test_tcg_n02_mime_type.rs` |
| `Fabushi/SourceFiles/core/phone_click_handler.cpp` | `TCG-N02` | `PhoneClickHandler` | `crates/fabushi_core/src/core/phone_click_handler.rs` | 367 | `tests/test_tcg_n02_phone_click_handler.rs` |
| `Fabushi/SourceFiles/core/phone_click_handler.h` | `TCG-N02` | `PhoneClickHandler` | `crates/fabushi_core/src/core/phone_click_handler.rs` | 30 | `tests/test_tcg_n02_phone_click_handler.rs` |
| `Fabushi/SourceFiles/core/proxy_rotation_manager.cpp` | `TCG-N35` | `ProxyRotationManager` | `crates/fabushi_core/src/core/proxy_rotation_manager.rs` | 364 | `tests/test_tcg_n35_proxy_rotation_manager.rs` |
| `Fabushi/SourceFiles/core/proxy_rotation_manager.h` | `TCG-N35` | `ProxyRotationManager` | `crates/fabushi_core/src/core/proxy_rotation_manager.rs` | 80 | `tests/test_tcg_n35_proxy_rotation_manager.rs` |
| `Fabushi/SourceFiles/core/sandbox.cpp` | `TCG-N02` | `Sandbox` | `crates/fabushi_core/src/core/sandbox.rs` | 892 | `tests/test_tcg_n02_sandbox.rs` |
| `Fabushi/SourceFiles/core/sandbox.h` | `TCG-N02` | `Sandbox` | `crates/fabushi_core/src/core/sandbox.rs` | 157 | `tests/test_tcg_n02_sandbox.rs` |
| `Fabushi/SourceFiles/core/shortcuts.cpp` | `TCG-N45` | `Shortcuts` | `crates/fabushi_core/src/core/shortcuts.rs` | 1135 | `tests/test_tcg_n45_shortcuts.rs` |
| `Fabushi/SourceFiles/core/shortcuts.h` | `TCG-N45` | `Shortcuts` | `crates/fabushi_core/src/core/shortcuts.rs` | 194 | `tests/test_tcg_n45_shortcuts.rs` |
| `Fabushi/SourceFiles/core/ton_explorer_url.cpp` | `TCG-N02` | `TonExplorerUrl` | `crates/fabushi_core/src/core/ton_explorer_url.rs` | 45 | `tests/test_tcg_n02_ton_explorer_url.rs` |
| `Fabushi/SourceFiles/core/ton_explorer_url.h` | `TCG-N02` | `TonExplorerUrl` | `crates/fabushi_core/src/core/ton_explorer_url.rs` | 23 | `tests/test_tcg_n02_ton_explorer_url.rs` |
| `Fabushi/SourceFiles/core/ui_integration.cpp` | `TCG-N02` | `UiIntegration` | `crates/fabushi_core/src/core/ui_integration.rs` | 623 | `tests/test_tcg_n02_ui_integration.rs` |
| `Fabushi/SourceFiles/core/ui_integration.h` | `TCG-N02` | `UiIntegration` | `crates/fabushi_core/src/core/ui_integration.rs` | 110 | `tests/test_tcg_n02_ui_integration.rs` |
| `Fabushi/SourceFiles/core/update_channel.h` | `TCG-N12` | `UpdateChannel` | `crates/fabushi_core/src/core/update_channel.rs` | 88 | `tests/test_tcg_n12_update_channel.rs` |
| `Fabushi/SourceFiles/core/update_checker.cpp` | `TCG-N02` | `UpdateChecker` | `crates/fabushi_core/src/core/update_checker.rs` | 2267 | `tests/test_tcg_n02_update_checker.rs` |
| `Fabushi/SourceFiles/core/update_checker.h` | `TCG-N02` | `UpdateChecker` | `crates/fabushi_core/src/core/update_checker.rs` | 60 | `tests/test_tcg_n02_update_checker.rs` |
| `Fabushi/SourceFiles/core/update_keys.cpp` | `TCG-N02` | `UpdateKeys` | `crates/fabushi_core/src/core/update_keys.rs` | 32 | `tests/test_tcg_n02_update_keys.rs` |
| `Fabushi/SourceFiles/core/update_keys.h` | `TCG-N02` | `UpdateKeys` | `crates/fabushi_core/src/core/update_keys.rs` | 22 | `tests/test_tcg_n02_update_keys.rs` |
| `Fabushi/SourceFiles/core/update_unpack.cpp` | `TCG-N02` | `UpdateUnpack` | `crates/fabushi_core/src/core/update_unpack.rs` | 292 | `tests/test_tcg_n02_update_unpack.rs` |
| `Fabushi/SourceFiles/core/update_unpack.h` | `TCG-N02` | `UpdateUnpack` | `crates/fabushi_core/src/core/update_unpack.rs` | 30 | `tests/test_tcg_n02_update_unpack.rs` |
| `Fabushi/SourceFiles/core/update_verify.cpp` | `TCG-N02` | `UpdateVerify` | `crates/fabushi_core/src/core/update_verify.rs` | 926 | `tests/test_tcg_n02_update_verify.rs` |
| `Fabushi/SourceFiles/core/update_verify.h` | `TCG-N02` | `UpdateVerify` | `crates/fabushi_core/src/core/update_verify.rs` | 202 | `tests/test_tcg_n02_update_verify.rs` |
| `Fabushi/SourceFiles/core/utils.cpp` | `TCG-N02` | `Utils` | `crates/fabushi_core/src/core/utils.rs` | 512 | `tests/test_tcg_n02_utils.rs` |
| `Fabushi/SourceFiles/core/utils.h` | `TCG-N02` | `Utils` | `crates/fabushi_core/src/core/utils.rs` | 127 | `tests/test_tcg_n02_utils.rs` |
| `Fabushi/SourceFiles/core/version.h` | `TCG-N02` | `Version` | `crates/fabushi_core/src/core/version.rs` | 28 | `tests/test_tcg_n02_version.rs` |
| `Fabushi/SourceFiles/core/websocket_client.cpp` | `TCG-N02` | `WebsocketClient` | `crates/fabushi_core/src/core/websocket_client.rs` | 310 | `tests/test_tcg_n02_websocket_client.rs` |
| `Fabushi/SourceFiles/core/websocket_client.h` | `TCG-N02` | `WebsocketClient` | `crates/fabushi_core/src/core/websocket_client.rs` | 67 | `tests/test_tcg_n02_websocket_client.rs` |
| `Fabushi/SourceFiles/logs.cpp` | `TCG-N02` | `Logs` | `crates/fabushi_core/src/core/logs.rs` | 609 | `tests/test_tcg_n02_logs.rs` |
| `Fabushi/SourceFiles/logs.h` | `TCG-N02` | `Logs` | `crates/fabushi_core/src/core/logs.rs` | 72 | `tests/test_tcg_n02_logs.rs` |
| `Fabushi/SourceFiles/settings.cpp` | `TCG-N02` | `Settings` | `crates/fabushi_core/src/core/settings.rs` | 65 | `tests/test_tcg_n02_settings.rs` |
| `Fabushi/SourceFiles/settings.h` | `TCG-N02` | `Settings` | `crates/fabushi_core/src/core/settings.rs` | 140 | `tests/test_tcg_n02_settings.rs` |
| `Fabushi/SourceFiles/stdafx.h` | `TCG-N02` | `Stdafx` | `crates/fabushi_core/src/core/stdafx.rs` | 145 | `tests/test_tcg_n02_stdafx.rs` |
| `Fabushi/SourceFiles/tde2e/tde2e_api.cpp` | `TCG-N02` | `Tde2eApi` | `crates/fabushi_core/src/core/tde2e_api.rs` | 638 | `tests/test_tcg_n02_tde2e_api.rs` |
| `Fabushi/SourceFiles/tde2e/tde2e_api.h` | `TCG-N02` | `Tde2eApi` | `crates/fabushi_core/src/core/tde2e_api.rs` | 201 | `tests/test_tcg_n02_tde2e_api.rs` |
| `Fabushi/SourceFiles/tde2e/tde2e_integration.cpp` | `TCG-N02` | `Tde2eIntegration` | `crates/fabushi_core/src/core/tde2e_integration.rs` | 27 | `tests/test_tcg_n02_tde2e_integration.rs` |
| `Fabushi/SourceFiles/tde2e/tde2e_integration.h` | `TCG-N02` | `Tde2eIntegration` | `crates/fabushi_core/src/core/tde2e_integration.rs` | 20 | `tests/test_tcg_n02_tde2e_integration.rs` |
| `Fabushi/SourceFiles/test/README.md` | `TCG-N02` | `ReadmeDoc` | `crates/fabushi_core/docs/README_doc.rs` | 123 | `tests/test_tcg_n02_README.rs` |
| `Fabushi/SourceFiles/test/docs/account-fixtures.md` | `TCG-N02` | `AccountFixturesDocsDoc` | `crates/fabushi_core/docs/account-fixtures_doc.rs` | 94 | `tests/test_tcg_n02_account_fixtures.rs` |
| `Fabushi/SourceFiles/test/docs/adding-helpers.md` | `TCG-N02` | `AddingHelpersDocsDoc` | `crates/fabushi_core/docs/adding-helpers_doc.rs` | 109 | `tests/test_tcg_n02_adding_helpers.rs` |
| `Fabushi/SourceFiles/test/docs/chat-lists.md` | `TCG-N11` | `ChatListsDocsDoc` | `crates/fabushi_core/docs/chat-lists_doc.rs` | 51 | `tests/test_tcg_n11_chat_lists.rs` |
| `Fabushi/SourceFiles/test/docs/diagnostics.md` | `TCG-N02` | `DiagnosticsDocsDoc` | `crates/fabushi_core/docs/diagnostics_doc.rs` | 117 | `tests/test_tcg_n02_diagnostics.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/README.md` | `TCG-N02` | `ReadmeDocsHelpersDoc` | `crates/fabushi_core/docs/README_doc.rs` | 73 | `tests/test_tcg_n02_README.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_activation.md` | `TCG-N02` | `TestActivationDocsHelpersDoc` | `crates/fabushi_core/docs/test_activation_doc.rs` | 19 | `tests/test_tcg_n02_test_activation.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_agent.md` | `TCG-N02` | `TestAgentDocsHelpersDoc` | `crates/fabushi_core/docs/test_agent_doc.rs` | 34 | `tests/test_tcg_n02_test_agent.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_animation_clock.md` | `TCG-N02` | `TestAnimationClockDocsHelpersDoc` | `crates/fabushi_core/docs/test_animation_clock_doc.rs` | 129 | `tests/test_tcg_n02_test_animation_clock.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_box_button.md` | `TCG-N02` | `TestBoxButtonDocsHelpersDoc` | `crates/fabushi_core/docs/test_box_button_doc.rs` | 24 | `tests/test_tcg_n02_test_box_button.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_capture.md` | `TCG-N02` | `TestCaptureDocsHelpersDoc` | `crates/fabushi_core/docs/test_capture_doc.rs` | 131 | `tests/test_tcg_n02_test_capture.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_chat_menu.md` | `TCG-N11` | `TestChatMenuDocsHelpersDoc` | `crates/fabushi_core/docs/test_chat_menu_doc.rs` | 64 | `tests/test_tcg_n11_test_chat_menu.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_clipboard.md` | `TCG-N09` | `TestClipboardDocsHelpersDoc` | `crates/fabushi_core/docs/test_clipboard_doc.rs` | 60 | `tests/test_tcg_n09_test_clipboard.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_console_lock.md` | `TCG-N02` | `TestConsoleLockDocsHelpersDoc` | `crates/fabushi_core/docs/test_console_lock_doc.rs` | 84 | `tests/test_tcg_n02_test_console_lock.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_corner_patch.md` | `TCG-N02` | `TestCornerPatchDocsHelpersDoc` | `crates/fabushi_core/docs/test_corner_patch_doc.rs` | 100 | `tests/test_tcg_n02_test_corner_patch.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_custom_emoji.md` | `TCG-N15` | `TestCustomEmojiDocsHelpersDoc` | `crates/fabushi_core/docs/test_custom_emoji_doc.rs` | 17 | `tests/test_tcg_n15_test_custom_emoji.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_gated_stage.md` | `TCG-N02` | `TestGatedStageDocsHelpersDoc` | `crates/fabushi_core/docs/test_gated_stage_doc.rs` | 19 | `tests/test_tcg_n02_test_gated_stage.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_gram_reconcile.md` | `CAP-06` | `TestGramReconcileDocsHelpersDoc` | `crates/fabushi_core/docs/test_gram_reconcile_doc.rs` | 103 | `tests/test_cap_06_test_gram_reconcile.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_history_fixtures.md` | `TCG-N02` | `TestHistoryFixturesDocsHelpersDoc` | `crates/fabushi_core/docs/test_history_fixtures_doc.rs` | 17 | `tests/test_tcg_n02_test_history_fixtures.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_hover.md` | `TCG-N02` | `TestHoverDocsHelpersDoc` | `crates/fabushi_core/docs/test_hover_doc.rs` | 17 | `tests/test_tcg_n02_test_hover.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_ink.md` | `TCG-N02` | `TestInkDocsHelpersDoc` | `crates/fabushi_core/docs/test_ink_doc.rs` | 80 | `tests/test_tcg_n02_test_ink.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_lang_pack.md` | `TCG-N44` | `TestLangPackDocsHelpersDoc` | `crates/fabushi_core/docs/test_lang_pack_doc.rs` | 42 | `tests/test_tcg_n44_test_lang_pack.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_launch_fuse.md` | `TCG-N02` | `TestLaunchFuseDocsHelpersDoc` | `crates/fabushi_core/docs/test_launch_fuse_doc.rs` | 16 | `tests/test_tcg_n02_test_launch_fuse.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_layer_root.md` | `TCG-N02` | `TestLayerRootDocsHelpersDoc` | `crates/fabushi_core/docs/test_layer_root_doc.rs` | 20 | `tests/test_tcg_n02_test_layer_root.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_log.md` | `TCG-N02` | `TestLogDocsHelpersDoc` | `crates/fabushi_core/docs/test_log_doc.rs` | 133 | `tests/test_tcg_n02_test_log.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_log_lines.md` | `TCG-N02` | `TestLogLinesDocsHelpersDoc` | `crates/fabushi_core/docs/test_log_lines_doc.rs` | 22 | `tests/test_tcg_n02_test_log_lines.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_log_scan_internal.md` | `TCG-N02` | `TestLogScanInternalDocsHelpersDoc` | `crates/fabushi_core/docs/test_log_scan_internal_doc.rs` | 32 | `tests/test_tcg_n02_test_log_scan_internal.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_mapped_target.md` | `TCG-N41` | `TestMappedTargetDocsHelpersDoc` | `crates/fabushi_core/docs/test_mapped_target_doc.rs` | 21 | `tests/test_tcg_n41_test_mapped_target.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_marking_read.md` | `TCG-N02` | `TestMarkingReadDocsHelpersDoc` | `crates/fabushi_core/docs/test_marking_read_doc.rs` | 45 | `tests/test_tcg_n02_test_marking_read.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_menu.md` | `TCG-N02` | `TestMenuDocsHelpersDoc` | `crates/fabushi_core/docs/test_menu_doc.rs` | 81 | `tests/test_tcg_n02_test_menu.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_messages.md` | `TCG-N02` | `TestMessagesDocsHelpersDoc` | `crates/fabushi_core/docs/test_messages_doc.rs` | 15 | `tests/test_tcg_n02_test_messages.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_notify_override.md` | `TCG-N32` | `TestNotifyOverrideDocsHelpersDoc` | `crates/fabushi_core/docs/test_notify_override_doc.rs` | 61 | `tests/test_tcg_n32_test_notify_override.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_open_handoff.md` | `TCG-N02` | `TestOpenHandoffDocsHelpersDoc` | `crates/fabushi_core/docs/test_open_handoff_doc.rs` | 16 | `tests/test_tcg_n02_test_open_handoff.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_palette.md` | `TCG-N31` | `TestPaletteDocsHelpersDoc` | `crates/fabushi_core/docs/test_palette_doc.rs` | 78 | `tests/test_tcg_n31_test_palette.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_panel.md` | `TCG-N02` | `TestPanelDocsHelpersDoc` | `crates/fabushi_core/docs/test_panel_doc.rs` | 37 | `tests/test_tcg_n02_test_panel.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_post_paint.md` | `TCG-N02` | `TestPostPaintDocsHelpersDoc` | `crates/fabushi_core/docs/test_post_paint_doc.rs` | 104 | `tests/test_tcg_n02_test_post_paint.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_press_origin.md` | `TCG-N02` | `TestPressOriginDocsHelpersDoc` | `crates/fabushi_core/docs/test_press_origin_doc.rs` | 49 | `tests/test_tcg_n02_test_press_origin.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_probe.md` | `TCG-N02` | `TestProbeDocsHelpersDoc` | `crates/fabushi_core/docs/test_probe_doc.rs` | 49 | `tests/test_tcg_n02_test_probe.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_publication_identity_scan.md` | `TCG-N02` | `TestPublicationIdentityScanDocsHelpersDoc` | `crates/fabushi_core/docs/test_publication_identity_scan_doc.rs` | 161 | `tests/test_tcg_n02_test_publication_identity_scan.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_publication_identity_scan_self_test.md` | `TCG-N02` | `TestPublicationIdentityScanSelfTestDocsHelpersDoc` | `crates/fabushi_core/docs/test_publication_identity_scan_self_test_doc.rs` | 28 | `tests/test_tcg_n02_test_publication_identity_scan_self_test.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_queued_drag.md` | `TCG-N02` | `TestQueuedDragDocsHelpersDoc` | `crates/fabushi_core/docs/test_queued_drag_doc.rs` | 40 | `tests/test_tcg_n02_test_queued_drag.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_rpc_fixture.md` | `TCG-N02` | `TestRpcFixtureDocsHelpersDoc` | `crates/fabushi_core/docs/test_rpc_fixture_doc.rs` | 29 | `tests/test_tcg_n02_test_rpc_fixture.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_rpc_retry.md` | `TCG-N02` | `TestRpcRetryDocsHelpersDoc` | `crates/fabushi_core/docs/test_rpc_retry_doc.rs` | 22 | `tests/test_tcg_n02_test_rpc_retry.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_runner.md` | `TCG-N02` | `TestRunnerDocsHelpersDoc` | `crates/fabushi_core/docs/test_runner_doc.rs` | 89 | `tests/test_tcg_n02_test_runner.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_scenario.md` | `TCG-N02` | `TestScenarioDocsHelpersDoc` | `crates/fabushi_core/docs/test_scenario_doc.rs` | 19 | `tests/test_tcg_n02_test_scenario.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_secrecy_scan.md` | `TCG-N02` | `TestSecrecyScanDocsHelpersDoc` | `crates/fabushi_core/docs/test_secrecy_scan_doc.rs` | 219 | `tests/test_tcg_n02_test_secrecy_scan.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_session_gate.md` | `TCG-N02` | `TestSessionGateDocsHelpersDoc` | `crates/fabushi_core/docs/test_session_gate_doc.rs` | 131 | `tests/test_tcg_n02_test_session_gate.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_style.md` | `TCG-N02` | `TestStyleDocsHelpersDoc` | `crates/fabushi_core/docs/test_style_doc.rs` | 16 | `tests/test_tcg_n02_test_style.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_text_drop.md` | `TCG-N02` | `TestTextDropDocsHelpersDoc` | `crates/fabushi_core/docs/test_text_drop_doc.rs` | 25 | `tests/test_tcg_n02_test_text_drop.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_text_reads.md` | `TCG-N02` | `TestTextReadsDocsHelpersDoc` | `crates/fabushi_core/docs/test_text_reads_doc.rs` | 21 | `tests/test_tcg_n02_test_text_reads.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_toast_capture.md` | `TCG-N02` | `TestToastCaptureDocsHelpersDoc` | `crates/fabushi_core/docs/test_toast_capture_doc.rs` | 31 | `tests/test_tcg_n02_test_toast_capture.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_transfer.md` | `TCG-N02` | `TestTransferDocsHelpersDoc` | `crates/fabushi_core/docs/test_transfer_doc.rs` | 16 | `tests/test_tcg_n02_test_transfer.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_via_window.md` | `TCG-N02` | `TestViaWindowDocsHelpersDoc` | `crates/fabushi_core/docs/test_via_window_doc.rs` | 21 | `tests/test_tcg_n02_test_via_window.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_wallet_intercept.md` | `CAP-06` | `TestWalletInterceptDocsHelpersDoc` | `crates/fabushi_core/docs/test_wallet_intercept_doc.rs` | 49 | `tests/test_cap_06_test_wallet_intercept.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_wallet_ready.md` | `CAP-06` | `TestWalletReadyDocsHelpersDoc` | `crates/fabushi_core/docs/test_wallet_ready_doc.rs` | 19 | `tests/test_cap_06_test_wallet_ready.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_web_cache.md` | `TCG-N34` | `TestWebCacheDocsHelpersDoc` | `crates/fabushi_core/docs/test_web_cache_doc.rs` | 32 | `tests/test_tcg_n34_test_web_cache.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_wheel.md` | `TCG-N02` | `TestWheelDocsHelpersDoc` | `crates/fabushi_core/docs/test_wheel_doc.rs` | 19 | `tests/test_tcg_n02_test_wheel.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_widgets.md` | `TCG-N02` | `TestWidgetsDocsHelpersDoc` | `crates/fabushi_core/docs/test_widgets_doc.rs` | 149 | `tests/test_tcg_n02_test_widgets.rs` |
| `Fabushi/SourceFiles/test/docs/helpers/test_window_exposure.md` | `TCG-N02` | `TestWindowExposureDocsHelpersDoc` | `crates/fabushi_core/docs/test_window_exposure_doc.rs` | 74 | `tests/test_tcg_n02_test_window_exposure.rs` |
| `Fabushi/SourceFiles/test/docs/launch.md` | `TCG-N02` | `LaunchDocsDoc` | `crates/fabushi_core/docs/launch_doc.rs` | 73 | `tests/test_tcg_n02_launch.rs` |
| `Fabushi/SourceFiles/test/docs/media-fixtures.md` | `TCG-N02` | `MediaFixturesDocsDoc` | `crates/fabushi_core/docs/media-fixtures_doc.rs` | 47 | `tests/test_tcg_n02_media_fixtures.rs` |
| `Fabushi/SourceFiles/test/docs/overlay-example.md` | `TCG-N02` | `OverlayExampleDocsDoc` | `crates/fabushi_core/docs/overlay-example_doc.rs` | 76 | `tests/test_tcg_n02_overlay_example.rs` |
| `Fabushi/SourceFiles/test/docs/scenarios.md` | `TCG-N02` | `ScenariosDocsDoc` | `crates/fabushi_core/docs/scenarios_doc.rs` | 47 | `tests/test_tcg_n02_scenarios.rs` |
| `Fabushi/SourceFiles/test/docs/teardown.md` | `TCG-N02` | `TeardownDocsDoc` | `crates/fabushi_core/docs/teardown_doc.rs` | 58 | `tests/test_tcg_n02_teardown.rs` |
| `Fabushi/SourceFiles/test/test_activation.cpp` | `TCG-N02` | `TestActivation` | `crates/fabushi_core/src/core/test_activation.rs` | 453 | `tests/test_tcg_n02_test_activation.rs` |
| `Fabushi/SourceFiles/test/test_activation.h` | `TCG-N02` | `TestActivation` | `crates/fabushi_core/src/core/test_activation.rs` | 69 | `tests/test_tcg_n02_test_activation.rs` |
| `Fabushi/SourceFiles/test/test_agent.cpp` | `TCG-N02` | `TestAgent` | `crates/fabushi_core/src/core/test_agent.rs` | 424 | `tests/test_tcg_n02_test_agent.rs` |
| `Fabushi/SourceFiles/test/test_agent.h` | `TCG-N02` | `TestAgent` | `crates/fabushi_core/src/core/test_agent.rs` | 105 | `tests/test_tcg_n02_test_agent.rs` |
| `Fabushi/SourceFiles/test/test_animation_clock.cpp` | `TCG-N02` | `TestAnimationClock` | `crates/fabushi_core/src/core/test_animation_clock.rs` | 805 | `tests/test_tcg_n02_test_animation_clock.rs` |
| `Fabushi/SourceFiles/test/test_animation_clock.h` | `TCG-N02` | `TestAnimationClock` | `crates/fabushi_core/src/core/test_animation_clock.rs` | 303 | `tests/test_tcg_n02_test_animation_clock.rs` |
| `Fabushi/SourceFiles/test/test_box_button.cpp` | `TCG-N02` | `TestBoxButton` | `crates/fabushi_core/src/core/test_box_button.rs` | 993 | `tests/test_tcg_n02_test_box_button.rs` |
| `Fabushi/SourceFiles/test/test_box_button.h` | `TCG-N02` | `TestBoxButton` | `crates/fabushi_core/src/core/test_box_button.rs` | 158 | `tests/test_tcg_n02_test_box_button.rs` |
| `Fabushi/SourceFiles/test/test_capture.cpp` | `TCG-N02` | `TestCapture` | `crates/fabushi_core/src/core/test_capture.rs` | 748 | `tests/test_tcg_n02_test_capture.rs` |
| `Fabushi/SourceFiles/test/test_capture.h` | `TCG-N02` | `TestCapture` | `crates/fabushi_core/src/core/test_capture.rs` | 311 | `tests/test_tcg_n02_test_capture.rs` |
| `Fabushi/SourceFiles/test/test_chat_menu.cpp` | `TCG-N11` | `TestChatMenu` | `crates/fabushi_core/src/core/test_chat_menu.rs` | 2992 | `tests/test_tcg_n11_test_chat_menu.rs` |
| `Fabushi/SourceFiles/test/test_chat_menu.h` | `TCG-N11` | `TestChatMenu` | `crates/fabushi_core/src/core/test_chat_menu.rs` | 352 | `tests/test_tcg_n11_test_chat_menu.rs` |
| `Fabushi/SourceFiles/test/test_clipboard.cpp` | `TCG-N09` | `TestClipboard` | `crates/fabushi_core/src/core/test_clipboard.rs` | 1044 | `tests/test_tcg_n09_test_clipboard.rs` |
| `Fabushi/SourceFiles/test/test_clipboard.h` | `TCG-N09` | `TestClipboard` | `crates/fabushi_core/src/core/test_clipboard.rs` | 292 | `tests/test_tcg_n09_test_clipboard.rs` |
| `Fabushi/SourceFiles/test/test_console_lock.cpp` | `TCG-N02` | `TestConsoleLock` | `crates/fabushi_core/src/core/test_console_lock.rs` | 222 | `tests/test_tcg_n02_test_console_lock.rs` |
| `Fabushi/SourceFiles/test/test_console_lock.h` | `TCG-N02` | `TestConsoleLock` | `crates/fabushi_core/src/core/test_console_lock.rs` | 147 | `tests/test_tcg_n02_test_console_lock.rs` |
| `Fabushi/SourceFiles/test/test_corner_patch.cpp` | `TCG-N02` | `TestCornerPatch` | `crates/fabushi_core/src/core/test_corner_patch.rs` | 1510 | `tests/test_tcg_n02_test_corner_patch.rs` |
| `Fabushi/SourceFiles/test/test_corner_patch.h` | `TCG-N02` | `TestCornerPatch` | `crates/fabushi_core/src/core/test_corner_patch.rs` | 383 | `tests/test_tcg_n02_test_corner_patch.rs` |
| `Fabushi/SourceFiles/test/test_custom_emoji.cpp` | `TCG-N15` | `TestCustomEmoji` | `crates/fabushi_core/src/core/test_custom_emoji.rs` | 97 | `tests/test_tcg_n15_test_custom_emoji.rs` |
| `Fabushi/SourceFiles/test/test_custom_emoji.h` | `TCG-N15` | `TestCustomEmoji` | `crates/fabushi_core/src/core/test_custom_emoji.rs` | 62 | `tests/test_tcg_n15_test_custom_emoji.rs` |
| `Fabushi/SourceFiles/test/test_gated_stage.cpp` | `TCG-N02` | `TestGatedStage` | `crates/fabushi_core/src/core/test_gated_stage.rs` | 77 | `tests/test_tcg_n02_test_gated_stage.rs` |
| `Fabushi/SourceFiles/test/test_gated_stage.h` | `TCG-N02` | `TestGatedStage` | `crates/fabushi_core/src/core/test_gated_stage.rs` | 50 | `tests/test_tcg_n02_test_gated_stage.rs` |
| `Fabushi/SourceFiles/test/test_gram_reconcile.cpp` | `CAP-06` | `TestGramReconcile` | `crates/fabushi_core/src/core/test_gram_reconcile.rs` | 1381 | `tests/test_cap_06_test_gram_reconcile.rs` |
| `Fabushi/SourceFiles/test/test_gram_reconcile.h` | `CAP-06` | `TestGramReconcile` | `crates/fabushi_core/src/core/test_gram_reconcile.rs` | 230 | `tests/test_cap_06_test_gram_reconcile.rs` |
| `Fabushi/SourceFiles/test/test_history_fixtures.cpp` | `TCG-N02` | `TestHistoryFixtures` | `crates/fabushi_core/src/core/test_history_fixtures.rs` | 135 | `tests/test_tcg_n02_test_history_fixtures.rs` |
| `Fabushi/SourceFiles/test/test_history_fixtures.h` | `TCG-N02` | `TestHistoryFixtures` | `crates/fabushi_core/src/core/test_history_fixtures.rs` | 95 | `tests/test_tcg_n02_test_history_fixtures.rs` |
| `Fabushi/SourceFiles/test/test_hover.cpp` | `TCG-N02` | `TestHover` | `crates/fabushi_core/src/core/test_hover.rs` | 529 | `tests/test_tcg_n02_test_hover.rs` |
| `Fabushi/SourceFiles/test/test_hover.h` | `TCG-N02` | `TestHover` | `crates/fabushi_core/src/core/test_hover.rs` | 54 | `tests/test_tcg_n02_test_hover.rs` |
| `Fabushi/SourceFiles/test/test_ink.cpp` | `TCG-N02` | `TestInk` | `crates/fabushi_core/src/core/test_ink.rs` | 2346 | `tests/test_tcg_n02_test_ink.rs` |
| `Fabushi/SourceFiles/test/test_ink.h` | `TCG-N02` | `TestInk` | `crates/fabushi_core/src/core/test_ink.rs` | 393 | `tests/test_tcg_n02_test_ink.rs` |
| `Fabushi/SourceFiles/test/test_lang_pack.cpp` | `TCG-N44` | `TestLangPack` | `crates/fabushi_core/src/core/test_lang_pack.rs` | 939 | `tests/test_tcg_n44_test_lang_pack.rs` |
| `Fabushi/SourceFiles/test/test_lang_pack.h` | `TCG-N44` | `TestLangPack` | `crates/fabushi_core/src/core/test_lang_pack.rs` | 404 | `tests/test_tcg_n44_test_lang_pack.rs` |
| `Fabushi/SourceFiles/test/test_launch_fuse.cpp` | `TCG-N02` | `TestLaunchFuse` | `crates/fabushi_core/src/core/test_launch_fuse.rs` | 134 | `tests/test_tcg_n02_test_launch_fuse.rs` |
| `Fabushi/SourceFiles/test/test_launch_fuse.h` | `TCG-N02` | `TestLaunchFuse` | `crates/fabushi_core/src/core/test_launch_fuse.rs` | 63 | `tests/test_tcg_n02_test_launch_fuse.rs` |
| `Fabushi/SourceFiles/test/test_layer_root.cpp` | `TCG-N02` | `TestLayerRoot` | `crates/fabushi_core/src/core/test_layer_root.rs` | 450 | `tests/test_tcg_n02_test_layer_root.rs` |
| `Fabushi/SourceFiles/test/test_layer_root.h` | `TCG-N02` | `TestLayerRoot` | `crates/fabushi_core/src/core/test_layer_root.rs` | 59 | `tests/test_tcg_n02_test_layer_root.rs` |
| `Fabushi/SourceFiles/test/test_log.cpp` | `TCG-N02` | `TestLog` | `crates/fabushi_core/src/core/test_log.rs` | 237 | `tests/test_tcg_n02_test_log.rs` |
| `Fabushi/SourceFiles/test/test_log.h` | `TCG-N02` | `TestLog` | `crates/fabushi_core/src/core/test_log.rs` | 181 | `tests/test_tcg_n02_test_log.rs` |
| `Fabushi/SourceFiles/test/test_log_lines.cpp` | `TCG-N02` | `TestLogLines` | `crates/fabushi_core/src/core/test_log_lines.rs` | 251 | `tests/test_tcg_n02_test_log_lines.rs` |
| `Fabushi/SourceFiles/test/test_log_lines.h` | `TCG-N02` | `TestLogLines` | `crates/fabushi_core/src/core/test_log_lines.rs` | 88 | `tests/test_tcg_n02_test_log_lines.rs` |
| `Fabushi/SourceFiles/test/test_log_scan_internal.h` | `TCG-N02` | `TestLogScanInternal` | `crates/fabushi_core/src/core/test_log_scan_internal.rs` | 37 | `tests/test_tcg_n02_test_log_scan_internal.rs` |
| `Fabushi/SourceFiles/test/test_mapped_target.cpp` | `TCG-N41` | `TestMappedTarget` | `crates/fabushi_core/src/core/test_mapped_target.rs` | 516 | `tests/test_tcg_n41_test_mapped_target.rs` |
| `Fabushi/SourceFiles/test/test_mapped_target.h` | `TCG-N41` | `TestMappedTarget` | `crates/fabushi_core/src/core/test_mapped_target.rs` | 47 | `tests/test_tcg_n41_test_mapped_target.rs` |
| `Fabushi/SourceFiles/test/test_marking_read.cpp` | `TCG-N02` | `TestMarkingRead` | `crates/fabushi_core/src/core/test_marking_read.rs` | 497 | `tests/test_tcg_n02_test_marking_read.rs` |
| `Fabushi/SourceFiles/test/test_marking_read.h` | `TCG-N02` | `TestMarkingRead` | `crates/fabushi_core/src/core/test_marking_read.rs` | 87 | `tests/test_tcg_n02_test_marking_read.rs` |
| `Fabushi/SourceFiles/test/test_menu.cpp` | `TCG-N02` | `TestMenu` | `crates/fabushi_core/src/core/test_menu.rs` | 1617 | `tests/test_tcg_n02_test_menu.rs` |
| `Fabushi/SourceFiles/test/test_menu.h` | `TCG-N02` | `TestMenu` | `crates/fabushi_core/src/core/test_menu.rs` | 449 | `tests/test_tcg_n02_test_menu.rs` |
| `Fabushi/SourceFiles/test/test_messages.cpp` | `TCG-N02` | `TestMessages` | `crates/fabushi_core/src/core/test_messages.rs` | 274 | `tests/test_tcg_n02_test_messages.rs` |
| `Fabushi/SourceFiles/test/test_messages.h` | `TCG-N02` | `TestMessages` | `crates/fabushi_core/src/core/test_messages.rs` | 43 | `tests/test_tcg_n02_test_messages.rs` |
| `Fabushi/SourceFiles/test/test_notify_override.cpp` | `TCG-N32` | `TestNotifyOverride` | `crates/fabushi_core/src/core/test_notify_override.rs` | 1160 | `tests/test_tcg_n32_test_notify_override.rs` |
| `Fabushi/SourceFiles/test/test_notify_override.h` | `TCG-N32` | `TestNotifyOverride` | `crates/fabushi_core/src/core/test_notify_override.rs` | 430 | `tests/test_tcg_n32_test_notify_override.rs` |
| `Fabushi/SourceFiles/test/test_open_handoff.cpp` | `TCG-N02` | `TestOpenHandoff` | `crates/fabushi_core/src/core/test_open_handoff.rs` | 255 | `tests/test_tcg_n02_test_open_handoff.rs` |
| `Fabushi/SourceFiles/test/test_open_handoff.h` | `TCG-N02` | `TestOpenHandoff` | `crates/fabushi_core/src/core/test_open_handoff.rs` | 77 | `tests/test_tcg_n02_test_open_handoff.rs` |
| `Fabushi/SourceFiles/test/test_palette.cpp` | `TCG-N31` | `TestPalette` | `crates/fabushi_core/src/core/test_palette.rs` | 1584 | `tests/test_tcg_n31_test_palette.rs` |
| `Fabushi/SourceFiles/test/test_palette.h` | `TCG-N31` | `TestPalette` | `crates/fabushi_core/src/core/test_palette.rs` | 365 | `tests/test_tcg_n31_test_palette.rs` |
| `Fabushi/SourceFiles/test/test_panel.cpp` | `TCG-N02` | `TestPanel` | `crates/fabushi_core/src/core/test_panel.rs` | 827 | `tests/test_tcg_n02_test_panel.rs` |
| `Fabushi/SourceFiles/test/test_panel.h` | `TCG-N02` | `TestPanel` | `crates/fabushi_core/src/core/test_panel.rs` | 309 | `tests/test_tcg_n02_test_panel.rs` |
| `Fabushi/SourceFiles/test/test_post_paint.cpp` | `TCG-N02` | `TestPostPaint` | `crates/fabushi_core/src/core/test_post_paint.rs` | 1461 | `tests/test_tcg_n02_test_post_paint.rs` |
| `Fabushi/SourceFiles/test/test_post_paint.h` | `TCG-N02` | `TestPostPaint` | `crates/fabushi_core/src/core/test_post_paint.rs` | 350 | `tests/test_tcg_n02_test_post_paint.rs` |
| `Fabushi/SourceFiles/test/test_press_origin.cpp` | `TCG-N02` | `TestPressOrigin` | `crates/fabushi_core/src/core/test_press_origin.rs` | 2166 | `tests/test_tcg_n02_test_press_origin.rs` |
| `Fabushi/SourceFiles/test/test_press_origin.h` | `TCG-N02` | `TestPressOrigin` | `crates/fabushi_core/src/core/test_press_origin.rs` | 190 | `tests/test_tcg_n02_test_press_origin.rs` |
| `Fabushi/SourceFiles/test/test_probe.cpp` | `TCG-N02` | `TestProbe` | `crates/fabushi_core/src/core/test_probe.rs` | 384 | `tests/test_tcg_n02_test_probe.rs` |
| `Fabushi/SourceFiles/test/test_probe.h` | `TCG-N02` | `TestProbe` | `crates/fabushi_core/src/core/test_probe.rs` | 303 | `tests/test_tcg_n02_test_probe.rs` |
| `Fabushi/SourceFiles/test/test_publication_identity_scan.cpp` | `TCG-N02` | `TestPublicationIdentityScan` | `crates/fabushi_core/src/core/test_publication_identity_scan.rs` | 1272 | `tests/test_tcg_n02_test_publication_identity_scan.rs` |
| `Fabushi/SourceFiles/test/test_publication_identity_scan.h` | `TCG-N02` | `TestPublicationIdentityScan` | `crates/fabushi_core/src/core/test_publication_identity_scan.rs` | 159 | `tests/test_tcg_n02_test_publication_identity_scan.rs` |
| `Fabushi/SourceFiles/test/test_publication_identity_scan_self_test.cpp` | `TCG-N02` | `TestPublicationIdentityScanSelfTest` | `crates/fabushi_core/src/core/test_publication_identity_scan_self_test.rs` | 1298 | `tests/test_tcg_n02_test_publication_identity_scan_self_test.rs` |
| `Fabushi/SourceFiles/test/test_queued_drag.cpp` | `TCG-N02` | `TestQueuedDrag` | `crates/fabushi_core/src/core/test_queued_drag.rs` | 766 | `tests/test_tcg_n02_test_queued_drag.rs` |
| `Fabushi/SourceFiles/test/test_queued_drag.h` | `TCG-N02` | `TestQueuedDrag` | `crates/fabushi_core/src/core/test_queued_drag.rs` | 246 | `tests/test_tcg_n02_test_queued_drag.rs` |
| `Fabushi/SourceFiles/test/test_rpc_fixture.cpp` | `TCG-N02` | `TestRpcFixture` | `crates/fabushi_core/src/core/test_rpc_fixture.rs` | 459 | `tests/test_tcg_n02_test_rpc_fixture.rs` |
| `Fabushi/SourceFiles/test/test_rpc_fixture.h` | `TCG-N02` | `TestRpcFixture` | `crates/fabushi_core/src/core/test_rpc_fixture.rs` | 163 | `tests/test_tcg_n02_test_rpc_fixture.rs` |
| `Fabushi/SourceFiles/test/test_rpc_retry.cpp` | `TCG-N02` | `TestRpcRetry` | `crates/fabushi_core/src/core/test_rpc_retry.rs` | 322 | `tests/test_tcg_n02_test_rpc_retry.rs` |
| `Fabushi/SourceFiles/test/test_rpc_retry.h` | `TCG-N02` | `TestRpcRetry` | `crates/fabushi_core/src/core/test_rpc_retry.rs` | 63 | `tests/test_tcg_n02_test_rpc_retry.rs` |
| `Fabushi/SourceFiles/test/test_runner.cpp` | `TCG-N02` | `TestRunner` | `crates/fabushi_core/src/core/test_runner.rs` | 639 | `tests/test_tcg_n02_test_runner.rs` |
| `Fabushi/SourceFiles/test/test_runner.h` | `TCG-N02` | `TestRunner` | `crates/fabushi_core/src/core/test_runner.rs` | 168 | `tests/test_tcg_n02_test_runner.rs` |
| `Fabushi/SourceFiles/test/test_scenario.cpp` | `TCG-N02` | `TestScenario` | `crates/fabushi_core/src/core/test_scenario.rs` | 22 | `tests/test_tcg_n02_test_scenario.rs` |
| `Fabushi/SourceFiles/test/test_secrecy_scan.cpp` | `TCG-N02` | `TestSecrecyScan` | `crates/fabushi_core/src/core/test_secrecy_scan.rs` | 5709 | `tests/test_tcg_n02_test_secrecy_scan.rs` |
| `Fabushi/SourceFiles/test/test_secrecy_scan.h` | `TCG-N02` | `TestSecrecyScan` | `crates/fabushi_core/src/core/test_secrecy_scan.rs` | 360 | `tests/test_tcg_n02_test_secrecy_scan.rs` |
| `Fabushi/SourceFiles/test/test_session_gate.cpp` | `TCG-N02` | `TestSessionGate` | `crates/fabushi_core/src/core/test_session_gate.rs` | 1663 | `tests/test_tcg_n02_test_session_gate.rs` |
| `Fabushi/SourceFiles/test/test_session_gate.h` | `TCG-N02` | `TestSessionGate` | `crates/fabushi_core/src/core/test_session_gate.rs` | 432 | `tests/test_tcg_n02_test_session_gate.rs` |
| `Fabushi/SourceFiles/test/test_style.cpp` | `TCG-N02` | `TestStyle` | `crates/fabushi_core/src/core/test_style.rs` | 305 | `tests/test_tcg_n02_test_style.rs` |
| `Fabushi/SourceFiles/test/test_style.h` | `TCG-N02` | `TestStyle` | `crates/fabushi_core/src/core/test_style.rs` | 70 | `tests/test_tcg_n02_test_style.rs` |
| `Fabushi/SourceFiles/test/test_text_drop.cpp` | `TCG-N02` | `TestTextDrop` | `crates/fabushi_core/src/core/test_text_drop.rs` | 722 | `tests/test_tcg_n02_test_text_drop.rs` |
| `Fabushi/SourceFiles/test/test_text_drop.h` | `TCG-N02` | `TestTextDrop` | `crates/fabushi_core/src/core/test_text_drop.rs` | 56 | `tests/test_tcg_n02_test_text_drop.rs` |
| `Fabushi/SourceFiles/test/test_text_reads.cpp` | `TCG-N02` | `TestTextReads` | `crates/fabushi_core/src/core/test_text_reads.rs` | 188 | `tests/test_tcg_n02_test_text_reads.rs` |
| `Fabushi/SourceFiles/test/test_text_reads.h` | `TCG-N02` | `TestTextReads` | `crates/fabushi_core/src/core/test_text_reads.rs` | 82 | `tests/test_tcg_n02_test_text_reads.rs` |
| `Fabushi/SourceFiles/test/test_toast_capture.cpp` | `TCG-N02` | `TestToastCapture` | `crates/fabushi_core/src/core/test_toast_capture.rs` | 1067 | `tests/test_tcg_n02_test_toast_capture.rs` |
| `Fabushi/SourceFiles/test/test_toast_capture.h` | `TCG-N02` | `TestToastCapture` | `crates/fabushi_core/src/core/test_toast_capture.rs` | 204 | `tests/test_tcg_n02_test_toast_capture.rs` |
| `Fabushi/SourceFiles/test/test_transfer.cpp` | `TCG-N02` | `TestTransfer` | `crates/fabushi_core/src/core/test_transfer.rs` | 209 | `tests/test_tcg_n02_test_transfer.rs` |
| `Fabushi/SourceFiles/test/test_transfer.h` | `TCG-N02` | `TestTransfer` | `crates/fabushi_core/src/core/test_transfer.rs` | 83 | `tests/test_tcg_n02_test_transfer.rs` |
| `Fabushi/SourceFiles/test/test_via_window.cpp` | `TCG-N02` | `TestViaWindow` | `crates/fabushi_core/src/core/test_via_window.rs` | 551 | `tests/test_tcg_n02_test_via_window.rs` |
| `Fabushi/SourceFiles/test/test_via_window.h` | `TCG-N02` | `TestViaWindow` | `crates/fabushi_core/src/core/test_via_window.rs` | 76 | `tests/test_tcg_n02_test_via_window.rs` |
| `Fabushi/SourceFiles/test/test_wallet_intercept.cpp` | `CAP-06` | `TestWalletIntercept` | `crates/fabushi_core/src/core/test_wallet_intercept.rs` | 1525 | `tests/test_cap_06_test_wallet_intercept.rs` |
| `Fabushi/SourceFiles/test/test_wallet_intercept.h` | `CAP-06` | `TestWalletIntercept` | `crates/fabushi_core/src/core/test_wallet_intercept.rs` | 456 | `tests/test_cap_06_test_wallet_intercept.rs` |
| `Fabushi/SourceFiles/test/test_wallet_ready.cpp` | `CAP-06` | `TestWalletReady` | `crates/fabushi_core/src/core/test_wallet_ready.rs` | 426 | `tests/test_cap_06_test_wallet_ready.rs` |
| `Fabushi/SourceFiles/test/test_wallet_ready.h` | `CAP-06` | `TestWalletReady` | `crates/fabushi_core/src/core/test_wallet_ready.rs` | 167 | `tests/test_cap_06_test_wallet_ready.rs` |
| `Fabushi/SourceFiles/test/test_web_cache.cpp` | `TCG-N34` | `TestWebCache` | `crates/fabushi_core/src/core/test_web_cache.rs` | 446 | `tests/test_tcg_n34_test_web_cache.rs` |
| `Fabushi/SourceFiles/test/test_web_cache.h` | `TCG-N34` | `TestWebCache` | `crates/fabushi_core/src/core/test_web_cache.rs` | 86 | `tests/test_tcg_n34_test_web_cache.rs` |
| `Fabushi/SourceFiles/test/test_wheel.cpp` | `TCG-N02` | `TestWheel` | `crates/fabushi_core/src/core/test_wheel.rs` | 313 | `tests/test_tcg_n02_test_wheel.rs` |
| `Fabushi/SourceFiles/test/test_wheel.h` | `TCG-N02` | `TestWheel` | `crates/fabushi_core/src/core/test_wheel.rs` | 44 | `tests/test_tcg_n02_test_wheel.rs` |
| `Fabushi/SourceFiles/test/test_widgets.cpp` | `TCG-N02` | `TestWidgets` | `crates/fabushi_core/src/core/test_widgets.rs` | 1074 | `tests/test_tcg_n02_test_widgets.rs` |
| `Fabushi/SourceFiles/test/test_widgets.h` | `TCG-N02` | `TestWidgets` | `crates/fabushi_core/src/core/test_widgets.rs` | 568 | `tests/test_tcg_n02_test_widgets.rs` |
| `Fabushi/SourceFiles/test/test_window_exposure.cpp` | `TCG-N02` | `TestWindowExposure` | `crates/fabushi_core/src/core/test_window_exposure.rs` | 883 | `tests/test_tcg_n02_test_window_exposure.rs` |
| `Fabushi/SourceFiles/test/test_window_exposure.h` | `TCG-N02` | `TestWindowExposure` | `crates/fabushi_core/src/core/test_window_exposure.rs` | 172 | `tests/test_tcg_n02_test_window_exposure.rs` |
| `Fabushi/SourceFiles/tests/test_main.cpp` | `TCG-N02` | `TestMain` | `crates/fabushi_core/src/core/test_main.rs` | 226 | `tests/test_tcg_n02_test_main.rs` |
| `Fabushi/SourceFiles/tests/test_main.h` | `TCG-N02` | `TestMain` | `crates/fabushi_core/src/core/test_main.rs` | 116 | `tests/test_tcg_n02_test_main.rs` |
| `Fabushi/SourceFiles/tests/test_text.cpp` | `TCG-N02` | `TestText` | `crates/fabushi_core/src/core/test_text.rs` | 853 | `tests/test_tcg_n02_test_text.rs` |
| `Fabushi/SourceFiles/tests/test_update_unpack.cpp` | `TCG-N02` | `TestUpdateUnpack` | `crates/fabushi_core/src/core/test_update_unpack.rs` | 349 | `tests/test_tcg_n02_test_update_unpack.rs` |
| `Fabushi/SourceFiles/tests/test_update_verify.cpp` | `TCG-N02` | `TestUpdateVerify` | `crates/fabushi_core/src/core/test_update_verify.rs` | 928 | `tests/test_tcg_n02_test_update_verify.rs` |
| `Fabushi/SourceFiles/tests/test_updater_win.cpp` | `TCG-N02` | `TestUpdaterWin` | `crates/fabushi_core/src/core/test_updater_win.rs` | 232 | `tests/test_tcg_n02_test_updater_win.rs` |
| `Fabushi/SourceFiles/tray.cpp` | `TCG-N02` | `Tray` | `crates/fabushi_core/src/core/tray.rs` | 206 | `tests/test_tcg_n02_tray.rs` |
| `Fabushi/SourceFiles/tray.h` | `TCG-N02` | `Tray` | `crates/fabushi_core/src/core/tray.rs` | 47 | `tests/test_tcg_n02_tray.rs` |
| `Fabushi/SourceFiles/tray_accounts_menu.cpp` | `TCG-N02` | `TrayAccountsMenu` | `crates/fabushi_core/src/core/tray_accounts_menu.rs` | 84 | `tests/test_tcg_n02_tray_accounts_menu.rs` |
| `Fabushi/SourceFiles/tray_accounts_menu.h` | `TCG-N02` | `TrayAccountsMenu` | `crates/fabushi_core/src/core/tray_accounts_menu.rs` | 19 | `tests/test_tcg_n02_tray_accounts_menu.rs` |
| `Fabushi/SourceFiles/tray_accounts_menu_dummy.cpp` | `TCG-N02` | `TrayAccountsMenuDummy` | `crates/fabushi_core/src/core/tray_accounts_menu_dummy.rs` | 20 | `tests/test_tcg_n02_tray_accounts_menu_dummy.rs` |

## Deep Source Reading Evidence

### `Fabushi/SourceFiles/AGENTS.md`
- **Style Tokens**: asset:AGENTS.md
- **Target**: `AgentsDoc` in `crates/fabushi_core/docs/AGENTS_doc.rs`

### `Fabushi/SourceFiles/_other/packer.cpp`
- **Classes & Structs**: BIODeleter, V2Keys, uchar, uint32, int32
- **Core Methods & Signals**: QString::fromLatin1, Updates::ParseVerifiedManifest, QDateTime::currentSecsSinceEpoch, Updates::ChannelName, Updates::VerifyUpdate, Updates::MakeUpdateVersion
- **Target**: `Packer` in `crates/fabushi_core/src/core/packer.rs`

### `Fabushi/SourceFiles/_other/packer.h`
- **Style Tokens**: #include <QtCore/QCoreApplication>, #include <QtCore/QFileInfo>, #include <QtCore/QFile>, #include <QtCore/QDir>, #include <QtCore/QStringList>, #include <QtCore/QBuffer>
- **Target**: `Packer` in `crates/fabushi_core/src/core/packer.rs`

### `Fabushi/SourceFiles/_other/updater_linux.cpp`
- **Classes & Structs**: stat, tm, passwd
- **Core Methods & Signals**: do_mkdir, openLog, closeLog, writeLog, copyFile, remove_directory
- **Target**: `UpdaterLinux` in `crates/fabushi_core/src/core/updater_linux.rs`

### `Fabushi/SourceFiles/_other/zxcvbn_translit.cpp`
- **Classes & Structs**: Decoded
- **Core Methods & Signals**: Ui::TransliterateCyrillic, main, Fail
- **Target**: `ZxcvbnTranslit` in `crates/fabushi_core/src/core/zxcvbn_translit.rs`

### `Fabushi/SourceFiles/apiwrap.cpp`
- **Classes & Structs**: Callbacks, SharedCallback, PhotoFileLocationId, DocumentFileLocationId, UpdatedFileReferences, Flag, IndexAndMessageIds, MessageIdsByChannel, SendFlag, PageFlag, PendingFlag
- **Core Methods & Signals**: Editor::IsComposeBoxOpen, Core::App, QString::number, ApiWrap::ApiWrap, MTP::Sender, ApiWrap::~ApiWrap
- **Target**: `Apiwrap` in `crates/fabushi_core/src/core/apiwrap.rs`

### `Fabushi/SourceFiles/apiwrap.h`
- **Classes & Structs**: TaskQueue, HistoryItem, MessageGroupId, SendingAlbum, SendMediaType, FileLoadTo, ChatRestrictionsInfo, Session, RichPage, ReactionId, UpdatedFileReferences, WallPaper
- **Core Methods & Signals**: QString::number, details::ToString, ranges::accumulate, ToString, RequestKey, ApiWrap
- **Target**: `Apiwrap` in `crates/fabushi_core/src/core/apiwrap.rs`

### `Fabushi/SourceFiles/codegen/scheme/codegen_scheme.py`
- **Style Tokens**: asset:codegen_scheme.py
- **Target**: `CodegenSchemeSchemePyAsset` in `crates/fabushi_core/assets/codegen_scheme_py.rs`

### `Fabushi/SourceFiles/core/application.cpp`
- **Classes & Structs**: Application, State, WindowRaw, Command
- **Core Methods & Signals**: Clip::Finish, CrashReports::SetAnnotation, GL::CurrentANGLE, Application::Application, Integration::Create, Integration::Set
- **Target**: `Application` in `crates/fabushi_core/src/core/application.rs`

### `Fabushi/SourceFiles/core/application.h`
- **Classes & Structs**: History, BatterySaving, Integration, Databases, Controller, SavedWindows, System, EmojiKeywords, Domain, Account, Session, Instance
- **Core Methods & Signals**: run, hasActiveWindow, setActivePrimaryWindow, ensureSeparateWindowFor, closeWindow, windowActivated
- **Target**: `Application` in `crates/fabushi_core/src/core/application.rs`

