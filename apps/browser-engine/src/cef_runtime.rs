//! CEF 156 runtime initialization, browser command-line sanitization, and global
//! `RequestContextHandler` attachment (`DefaultRequestContextHandler`).

use std::sync::mpsc::Sender;

use cef::rc::Rc as _;
use cef::{
    App, BrowserProcessHandler, CefString, CommandLine, ImplApp, ImplBrowserProcessHandler,
    ImplCommandLine, RequestContextHandler, SchemeRegistrar, Settings, WrapApp,
    WrapBrowserProcessHandler, sys, wrap_app, wrap_browser_process_handler,
};

use crate::profile::Profile;

pub struct CefRuntime {
    profile: Profile,
    stub_root: Option<std::path::PathBuf>,
    stub_lock: Option<std::fs::File>,
    #[cfg(target_os = "macos")]
    _loader: cef::library_loader::LibraryLoader,
}

impl CefRuntime {
    /// `adapter_luid`: the app's GPU (`HighPart`, `LowPart`), for Chromium to render on;
    /// `locale`: the app's language as Chromium names it; `daily_driver`: opt-in human daily-driver
    /// mode (keeps agent-driven and preview tabs hardened); `pump`: where CEF's requests for its
    /// next work call go.
    #[allow(clippy::too_many_arguments)]
    pub fn initialize(
        profile: Profile,
        adapter_luid: Option<(i32, u32)>,
        locale: Option<&str>,
        ext_dirs: &[std::path::PathBuf],
        stub_root: Option<std::path::PathBuf>,
        stub_lock: Option<std::fs::File>,
        io_pipes: Option<String>,
        daily_driver: bool,
        custom_ca_spkis: Option<String>,
        proxy_compat_mode: bool,
        pump: Sender<crate::Event>,
        windows_sandbox_info: *mut std::ffi::c_void,
        main_args_override: Option<cef::MainArgs>,
    ) -> Self {
        #[cfg(windows)]
        assert!(
            !windows_sandbox_info.is_null(),
            "Windows browser engine requires sandbox_info from CEF bootstrap.exe (RunWinMain)"
        );
        #[cfg(not(windows))]
        let _ = (windows_sandbox_info, main_args_override);

        #[cfg(target_os = "macos")]
        crate::mac_app::ensure_ns_application();

        #[cfg(target_os = "macos")]
        let loader = {
            let exe = std::env::current_exe().expect("current_exe");
            let loader = cef::library_loader::LibraryLoader::new(&exe, false);
            assert!(loader.load(), "failed to load Chromium Embedded Framework");
            loader
        };

        let _ = cef::api_hash(sys::CEF_API_VERSION_LAST, 0);

        #[cfg(unix)]
        let exe_str = std::env::current_exe()
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_else(|| "opencode-browser-engine".into());
        #[cfg(unix)]
        let c_exe = std::ffi::CString::new(exe_str).unwrap();
        #[cfg(unix)]
        let argv = [c_exe.as_ptr()];
        #[cfg(unix)]
        let main_args = cef::MainArgs { argc: 1, argv: argv.as_ptr() as *mut *mut _ };
        #[cfg(windows)]
        let main_args = main_args_override.unwrap_or_else(|| cef::args::Args::new().as_main_args().clone());

        // Windows sandbox requires browser and subprocesses to share one executable (`bootstrap.exe`);
        // macOS finds its helper apps by bundle convention; Linux uses `opencode-browser-engine-helper`.
        #[cfg(target_os = "linux")]
        let browser_subprocess_path = std::env::current_exe()
            .ok()
            .map(|exe| exe.with_file_name(format!("opencode-browser-engine-helper{}", std::env::consts::EXE_SUFFIX)))
            .map(|helper| CefString::from(helper.to_string_lossy().as_ref()))
            .unwrap_or_default();
        #[cfg(not(target_os = "linux"))]
        let browser_subprocess_path = CefString::default();

        let ext_except = (!ext_dirs.is_empty()).then(|| {
            ext_dirs
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(",")
        });
        let user_data_dir = Some(profile.root.to_string_lossy().into_owned());
        let mut app = SidecarCefApp::new(
            adapter_luid.map(|(high, low)| format!("{high},{low}")),
            ext_except,
            io_pipes,
            daily_driver,
            user_data_dir,
            custom_ca_spkis,
            proxy_compat_mode,
            pump,
        );
        #[cfg(target_os = "macos")]
        let (kc_service, kc_account) = crate::mac_app::resolved_keychain_identity(&profile.lasting_root);
        let settings = Settings {
            browser_subprocess_path,
            windowless_rendering_enabled: 1,
            external_message_pump: 1,
            // Linux keeps revision 8's unsandboxed setup until a sandboxed Linux engine has run live.
            no_sandbox: if cfg!(target_os = "linux") { 1 } else { 0 },
            root_cache_path: CefString::from(profile.root.to_string_lossy().as_ref()),
            cache_path: CefString::from(profile.cache.to_string_lossy().as_ref()),
            persist_session_cookies: 1,
            log_severity: sys::cef_log_severity_t::LOGSEVERITY_WARNING.into(),
            // In the profile, not beside the executable (CEF's default), whose folder is the install.
            log_file: CefString::from(profile.root.join("debug.log").to_string_lossy().as_ref()),
            // Without one, Chromium follows the system's language. Pages hear the same language
            // first (Accept-Language, navigator.languages), then English.
            locale: locale
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(CefString::from)
                .unwrap_or_default(),
            accept_language_list: build_default_accept_language_list(locale)
                .map(|list| CefString::from(list.as_str()))
                .unwrap_or_default(),
            // Dedicated macOS Keychain item name (CEF PR #4247) so OSCrypt creates and owns
            // `"Fabushi Browser Safe Storage"` under Fabushi's Developer ID identity (with
            // read-only fallback to legacy `"OpenCode Browser Safe Storage"` for unmigrated profiles).
            #[cfg(target_os = "macos")]
            keychain_service_name: CefString::from(kc_service),
            #[cfg(target_os = "macos")]
            keychain_account_name: CefString::from(kc_account),
            ..Default::default()
        };
        #[cfg(windows)]
        let ok = cef::initialize(Some(&main_args), Some(&settings), Some(&mut app), windows_sandbox_info.cast());
        #[cfg(not(windows))]
        let ok = cef::initialize(Some(&main_args), Some(&settings), Some(&mut app), std::ptr::null_mut());
        assert_eq!(ok, 1, "cef::initialize failed");
        // A stated platform state for this revision, written once where anyone looks.
        #[cfg(target_os = "linux")]
        {
            use std::io::Write as _;
            eprintln!("browser engine: sandbox: off on Linux in this revision");
            if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(profile.root.join("debug.log")) {
                let _ = writeln!(log, "browser engine: sandbox: off on Linux in this revision");
            }
        }
        if let Some(global) = cef::request_context_get_global_context() {
            crate::preview::handler::ban_file_scheme(&global);
        }
        // Crash-leftover staged uploads were already reaped and the owned staging root initialized
        // in `lib.rs` BEFORE `"listening\n"`, so `CefRuntime::initialize` must never delete
        // `opencode-page-uploads` after the host socket has opened.

        Self {
            profile,
            stub_root,
            stub_lock,
            #[cfg(target_os = "macos")]
            _loader: loader,
        }
    }

    /// The profile and sibling isolated-downloads roots for `Downloads::open`.
    pub fn download_roots(&self) -> crate::downloads::DownloadRoots {
        crate::downloads::DownloadRoots {
            profile: self.profile.root.clone(),
            lasting_profile: self.profile.lasting_root.clone(),
            isolated_base: self.profile.isolated_downloads_base.clone(),
            temporary_profile: self.profile.temporary,
        }
    }

    /// Diagnostic reason if `download_roots().temporary_profile` is `true`.
    pub fn profile_fallback_reason(&self) -> Option<String> {
        self.profile.fallback_reason.clone()
    }
}

impl Drop for CefRuntime {
    fn drop(&mut self) {
        cef::shutdown();
        // Release the lock and remove `<stub_root>` (including `_rt/<ext_id>-<seq>` mirrors)
        // strictly AFTER `cef::shutdown()` so Windows has closed every Chromium handle inside it.
        drop(self.stub_lock.take());
        if let Some(root) = self.stub_root.take() {
            crate::extensions::integrity::cleanup_stub_root(&root);
        }
        // The pages' downloads and staged agent uploads end with the engine.
        crate::downloads::remove_owned(&self.profile.root);
        crate::downloads::remove_owned_isolated(&self.profile.isolated_downloads_base, std::process::id());
        crate::agent::remove_owned_uploads(&self.profile.root);
        if self.profile.temporary {
            let _ = std::fs::remove_dir_all(&self.profile.root);
        }
    }
}

/// Builds Chromium's `accept_language_list` for the sidecar's global `CefSettings`:
/// 1. Honors `FABUSHI_BROWSER_ACCEPT_LANGUAGE` when explicitly configured for a profile sidecar.
/// 2. Otherwise derives a deduplicated BCP-47 list from `locale` (e.g. `"ja-JP"` -> `"ja-JP,ja,en-US,en"`,
///    `"en-US"` -> `"en-US,en"`, `"en"` -> `"en"`).
fn build_default_accept_language_list(locale: Option<&str>) -> Option<String> {
    if let Ok(raw) = std::env::var("FABUSHI_BROWSER_ACCEPT_LANGUAGE")
        && let Some(normalized) = crate::context::format_cef_accept_language_list(&raw)
    {
        return Some(normalized);
    }
    let primary = locale.and_then(crate::context::format_cef_accept_language_list)?;
    let mut tags: Vec<String> = primary.split(',').map(str::to_owned).collect();
    if let Some(first) = tags.first().cloned()
        && let Some((base, _)) = first.split_once(['-', '_'])
        && !base.is_empty()
        && !tags.iter().any(|t| t.eq_ignore_ascii_case(base))
    {
        tags.push(base.to_owned());
    }
    let starts_en = tags
        .first()
        .is_some_and(|t| t.len() >= 2 && t.as_bytes()[..2].eq_ignore_ascii_case(b"en"));
    if !starts_en && !tags.iter().any(|t| t.eq_ignore_ascii_case("en-US")) {
        tags.push("en-US".to_owned());
    }
    if !tags.iter().any(|t| t.eq_ignore_ascii_case("en")) {
        tags.push("en".to_owned());
    }
    Some(tags.join(","))
}

/// Chromium features disabled in hardened mode (default) vs opt-in daily-driver mode.
///
/// Privacy, LAN isolation (`MediaRouter`, `Cast*`, `WebRtcHideLocalIpsWithMdns`), CEF stability
/// (`ConnectionAllowlists`), Google cloud telemetry (`AutofillServerCommunication`,
/// `PasswordLeakDetection`, `SafeBrowsing*`, `NetworkTimeServiceQuerying`, `AimEnabled`), and
/// Privacy Sandbox / built-in AI APIs stay disabled in BOTH modes; opt-in daily-driver mode
/// leaves local translation available for human browsing while per-context prefs control local
/// autofill on the human `Default` context only.
pub fn disabled_net_features(daily_driver: bool) -> &'static [&'static str] {
    const HARDENED_DISABLED_FEATURES: &[&str] = &[
        "MediaRouter",
        "DialMediaRouteProvider",
        "CastMediaRouteProvider",
        "WebRtcHideLocalIpsWithMdns",
        "ConnectionAllowlists",
        "AutofillServerCommunication",
        "NetworkTimeServiceQuerying",
        "AimEnabled",
        "SafeBrowsingHashPrefixRealTimeLookups",
        "ExtensionTelemetry",
        "PasswordLeakDetection",
        "AutofillEnableAccountWalletStorage",
        "BrowsingTopics",
        "Fledge",
        "AdInterestGroupAPI",
        "ConversionMeasurement",
        "SharedStorageAPI",
        "WebPayments",
        "ServiceWorkerPaymentApps",
        "TranslationAPI",
        "LanguageDetectionAPI",
        "OptimizationHints",
        "OptimizationHintsFetching",
        "OnDeviceModelService",
        "OptimizationGuideModelExecution",
        "Translate",
        "FencedFrames",
        "AIPromptAPI",
        "AISummarizationAPI",
        "AIWriterAPI",
        "AIRewriterAPI",
        "AIProofreadingAPI",
    ];
    const DAILY_DRIVER_DISABLED_FEATURES: &[&str] = &[
        "MediaRouter",
        "DialMediaRouteProvider",
        "CastMediaRouteProvider",
        "WebRtcHideLocalIpsWithMdns",
        "ConnectionAllowlists",
        "AutofillServerCommunication",
        "NetworkTimeServiceQuerying",
        "AimEnabled",
        "SafeBrowsingHashPrefixRealTimeLookups",
        "ExtensionTelemetry",
        "PasswordLeakDetection",
        "AutofillEnableAccountWalletStorage",
        "BrowsingTopics",
        "Fledge",
        "AdInterestGroupAPI",
        "ConversionMeasurement",
        "SharedStorageAPI",
        "WebPayments",
        "ServiceWorkerPaymentApps",
        "OptimizationHints",
        "OptimizationHintsFetching",
        "OnDeviceModelService",
        "OptimizationGuideModelExecution",
        "FencedFrames",
        "AIPromptAPI",
        "AISummarizationAPI",
        "AIWriterAPI",
        "AIRewriterAPI",
        "AIProofreadingAPI",
    ];
    if daily_driver {
        DAILY_DRIVER_DISABLED_FEATURES
    } else {
        HARDENED_DISABLED_FEATURES
    }
}

/// Extra Chromium network features disabled when running behind an HTTP egress proxy or
/// TLS-intercepting custom CA: prevents HTTPS/SVCB DNS queries (`UseDnsHttpsSvcb`) from
/// advertising ECH / HTTP/3 endpoints that HTTP-only or TLS-inspecting proxies reset.
pub fn proxy_compat_disabled_features(proxy_compat_mode: bool) -> &'static [&'static str] {
    if proxy_compat_mode {
        &["UseDnsHttpsSvcb"]
    } else {
        &[]
    }
}

wrap_app! {
    struct SidecarCefApp {
        // Chromium's `use-adapter-luid` (`HIGH,LOW`): the GPU the app's frames open on.
        adapter_luid: Option<String>,
        // Managed user-approved extension directories (`--disable-extensions-except`), or None to
        // pass `--disable-extensions`. Never allows host registry or external loaders.
        ext_except: Option<String>,
        // Windows only: anonymous non-inheritable pipe HANDLE pair for `--remote-debugging-pipe`.
        io_pipes: Option<String>,
        // Opt-in daily-driver mode for non-agent human tabs.
        daily_driver: bool,
        // Profile root passed to `--user-data-dir` when `custom_ca_spkis` is set (required by Chromium).
        user_data_dir: Option<String>,
        // Comma-separated Base64 SHA-256 SPKI hashes of user/system custom CAs (never global bypass).
        custom_ca_spkis: Option<String>,
        // True when a fixed egress proxy or custom CA is active (disables QUIC & HTTPS/SVCB).
        proxy_compat_mode: bool,
        pump: Sender<crate::Event>,
    }
    impl App {
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&cef::CefStringUtf16>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cmd) = command_line else { return };
            // Strip untrusted external switches on the browser process (`GetCommandLineW()` passes
            // through on Windows; `review-rd274.md` §7) before appending our controlled flags.
            let is_browser_process = process_type.is_none_or(|p| p.to_string().is_empty());
            if is_browser_process {
                for sw in [
                    "remote-debugging-port",
                    "remote-debugging-pipe",
                    "remote-debugging-io-pipes",
                    "load-extension",
                    "load-component-extension",
                    "disable-extensions-except",
                    "disable-extensions",
                    "disable-web-security",
                    "single-process",
                    "in-process-gpu",
                    "gpu-launcher",
                    "allow-file-access-from-files",
                    "user-data-dir",
                    "disable-site-isolation-trials",
                    "proxy-server",
                    "proxy-pac-url",
                    "proxy-bypass-list",
                    "host-resolver-rules",
                    "ignore-certificate-errors",
                    "ignore-certificate-errors-spki-list",
                    "use-mock-keychain",
                    "password-store",
                    "unsafely-treat-insecure-origin-as-secure",
                    "js-flags",
                    "renderer-cmd-prefix",
                    "utility-cmd-prefix",
                    "force-webrtc-ip-handling-policy",
                    "extensions-on-chrome-urls",
                    // Would turn back on what `disabled_net_features` and the component-updater
                    // source below turn off (READER-7 #624-S1).
                    "component-updater",
                    "enable-features",
                    "force-fieldtrials",
                    "force-fieldtrial-params",
                    "variations-server-url",
                ] {
                    cmd.remove_switch(Some(&sw.into()));
                }
                // Linux leaves these alone, as revision 8 did: with `no_sandbox` set, CEF itself puts
                // `--no-sandbox` and `--browser-subprocess-path` (the helper) here before this runs.
                #[cfg(not(target_os = "linux"))]
                for sw in [
                    "no-sandbox",
                    "no-sandbox-and-elevated",
                    "disable-gpu-sandbox",
                    "disable-seccomp-filter-sandbox",
                    "disable-namespace-sandbox",
                    "disable-setuid-sandbox",
                    "no-zygote",
                    "browser-subprocess-path",
                    "allow-no-sandbox-job",
                    "disable-win32k-lockdown",
                    "disable-renderer-code-integrity",
                ] {
                    cmd.remove_switch(Some(&sw.into()));
                }
                // Trust explicitly discovered custom CA SPKI pins (fail-closed: never global
                // `--ignore-certificate-errors`). Chromium requires `--user-data-dir` alongside
                // `--ignore-certificate-errors-spki-list`.
                if let (Some(spkis), Some(udir)) = (&self.custom_ca_spkis, &self.user_data_dir) {
                    cmd.append_switch_with_value(
                        Some(&"user-data-dir".into()),
                        Some(&udir.as_str().into()),
                    );
                    cmd.append_switch_with_value(
                        Some(&"ignore-certificate-errors-spki-list".into()),
                        Some(&spkis.as_str().into()),
                    );
                }
            }
            // Fabushi owns the window. CEF paints offscreen even when no display server is running.
            #[cfg(target_os = "linux")]
            crate::linux_gpu::configure(cmd);
            // Keep Chrome's host registry, component background extensions, & external loaders off:
            // with 0 user-approved extensions pass `--disable-extensions`; with >= 1 pass
            // `--disable-extensions-except=<inert_stub_dirs>` plus our private in-process CDP pipe.
            cmd.append_switch(Some(&"disable-component-extensions-with-background-pages".into()));
            if let Some(dirs) = &self.ext_except {
                cmd.append_switch_with_value(Some(&"disable-extensions-except".into()), Some(&dirs.as_str().into()));
                cmd.append_switch(Some(&"remote-debugging-pipe".into()));
                if let Some(pipes) = &self.io_pipes {
                    cmd.append_switch_with_value(Some(&"remote-debugging-io-pipes".into()), Some(&pipes.as_str().into()));
                }
            } else {
                cmd.append_switch(Some(&"disable-extensions".into()));
            }
            // Let `TabRequestHandler::auth_credentials` handle HTTP 401 challenges in OSR instead
            // of Chrome's native login dialog (which fails with `ERR_INVALID_AUTH_CREDENTIALS` on
            // windowless browsers; CEF issue #3603).
            cmd.append_switch(Some(&"disable-chrome-login-prompt".into()));
            // Route script-initiated pop-ups through `TabLifeSpanHandler::on_before_popup` (which
            // always returns `1` to cancel native windows and holds `user_gesture == 0` in the
            // host's "Pop-up blocked" bar) instead of silently swallowing them before CEF sees them.
            cmd.append_switch(Some(&"disable-popup-blocking".into()));
            // Windows keeps real DPAPI cookie encryption (silent, logon-bound).
            // macOS uses real Keychain encryption under `"Fabushi Browser Safe Storage"` (CEF PR #4247)
            // on valid Fabushi Developer ID builds whose keychain is unlocked
            // (`mac_app::decide_cookie_key`), while keeping `--use-mock-keychain` for every other
            // signature, `FABUSHI_BROWSER_MOCK_KEYCHAIN=1` runs, and locked or missing keychains,
            // so no run ever prompts; `Profile::open` keeps mock-key runs out of a Keychain profile.
            // Linux stays on `--password-store=basic` because Secret Service / KWallet can prompt
            // or stall when a keyring is locked or absent on desktop/headless Linux.
            #[cfg(target_os = "macos")]
            {
                if crate::mac_app::cookie_key() == crate::mac_app::CookieKey::Mock {
                    cmd.append_switch(Some(&"use-mock-keychain".into()));
                }
                // Keep OSR shared IOSurfaces in 8-bit SDR BGRA8 on macOS XDR/HDR displays so
                // MachReceiver's 4-byte-per-pixel copy never hits 10-bit/F16 pixel formats.
                cmd.append_switch_with_value(
                    Some(&"force-color-profile".into()),
                    Some(&"srgb".into()),
                );
            }
            #[cfg(target_os = "linux")]
            cmd.append_switch_with_value(Some(&"password-store".into()), Some(&"basic".into()));
            cmd.append_switch(Some(&"no-startup-window".into()));
            cmd.append_switch(Some(&"noerrdialogs".into()));
            cmd.append_switch(Some(&"hide-crash-restore-bubble".into()));
            cmd.append_switch(Some(&"disable-component-update".into()));
            cmd.append_switch(Some(&"disable-background-networking".into()));
            cmd.append_switch_with_value(
                Some(&"component-updater".into()),
                Some(&"url-source=http://127.0.0.1:9/".into()),
            );
            for sw in [
                "disable-client-side-phishing-detection",
                "safebrowsing-disable-auto-update",
                "safebrowsing-disable-download-protection",
                "disable-sync",
                "disable-field-trial-config",
                "disable-variations-seed-fetch",
            ] {
                cmd.append_switch(Some(&sw.into()));
            }
            if self.proxy_compat_mode {
                cmd.append_switch(Some(&"disable-quic".into()));
            }
            cmd.append_switch_with_value(
                Some(&"autoplay-policy".into()),
                Some(&"no-user-gesture-required".into()),
            );
            cmd.append_switch_with_value(
                Some(&"disable-blink-features".into()),
                Some(&"AutomationControlled,BackgroundFetch,PeriodicBackgroundSync,WebShare".into()),
            );
            let existing = CefString::from(&cmd.switch_value(Some(&"disable-features".into()))).to_string();
            cmd.remove_switch(Some(&"disable-features".into()));
            let mut features: Vec<&str> = existing
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            for &feat in disabled_net_features(self.daily_driver)
                .iter()
                .chain(proxy_compat_disabled_features(self.proxy_compat_mode))
            {
                if !features.contains(&feat) {
                    features.push(feat);
                }
            }
            let merged = features.join(",");
            cmd.append_switch_with_value(Some(&"disable-features".into()), Some(&merged.as_str().into()));
            cmd.append_switch_with_value(
                Some(&"force-webrtc-ip-handling-policy".into()),
                Some(&"disable_non_proxied_udp".into()),
            );
            if let Some(luid) = &self.adapter_luid {
                cmd.append_switch_with_value(Some(&"use-adapter-luid".into()), Some(&luid.as_str().into()));
            }
        }

        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            crate::preview::scheme::register(registrar);
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(SidecarProcessHandler::new(self.pump.clone()))
        }
    }
}

wrap_browser_process_handler! {
    struct SidecarProcessHandler {
        pump: Sender<crate::Event>,
    }
    impl BrowserProcessHandler {
        // Any thread: the main loop wakes for it.
        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            let _ = self.pump.send(crate::Event::Pump(delay_ms));
        }

        // Attach our global RequestContextHandler so extension service workers, offscreen
        // documents, and extension-origin initiators can never fetch or redirect to `file://`.
        fn default_request_context_handler(&self) -> Option<RequestContextHandler> {
            Some(crate::context::DefaultRequestContextHandler::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_driver_keeps_privacy_telemetry_and_lan_guards_disabled() {
        let hardened = disabled_net_features(false);
        let daily = disabled_net_features(true);

        // Critical LAN, privacy, cloud telemetry, and CEF crash guards stay off in BOTH modes.
        for must_stay_off in [
            "MediaRouter",
            "DialMediaRouteProvider",
            "CastMediaRouteProvider",
            "WebRtcHideLocalIpsWithMdns",
            "ConnectionAllowlists",
            "AutofillServerCommunication",
            "PasswordLeakDetection",
            "AutofillEnableAccountWalletStorage",
            "SafeBrowsingHashPrefixRealTimeLookups",
            "BrowsingTopics",
            "Fledge",
        ] {
            assert!(hardened.contains(&must_stay_off), "hardened missing {must_stay_off}");
            assert!(daily.contains(&must_stay_off), "daily_driver missing {must_stay_off}");
        }

        assert!(hardened.contains(&"Translate"));
        assert!(!daily.contains(&"Translate"));
    }

    #[test]
    fn proxy_compat_mode_disables_https_svcb_only_when_enabled() {
        assert!(proxy_compat_disabled_features(false).is_empty());
        assert_eq!(proxy_compat_disabled_features(true), &["UseDnsHttpsSvcb"]);
    }
}
