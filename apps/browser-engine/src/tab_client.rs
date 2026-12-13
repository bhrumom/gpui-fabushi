use std::sync::Arc;

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, Client, CommandHandler, ContextMenuHandler, DictionaryValue, ImplDictionaryValue, DialogHandler, DisplayHandler, DownloadHandler,
    FindHandler, Frame, FrameHandler, ImplBrowser, ImplClient, ImplFrame, ImplFrameHandler,
    ImplCommandHandler, ImplListValue, ImplProcessMessage, JsdialogHandler, LifeSpanHandler, LoadHandler,
    PermissionHandler, ProcessId, ProcessMessage, RenderHandler, RequestHandler, WrapClient,
    WindowOpenDisposition, WrapCommandHandler, WrapFrameHandler, sys, wrap_client, wrap_command_handler,
    wrap_frame_handler,
};

pub(crate) fn ping_renderer_pid(frame: &Frame) {
    if frame.is_main() == 0 {
        return;
    }
    if let Some(mut msg) = cef::process_message_create(Some(&"opencode.renderer_pid_ping".into())) {
        frame.send_process_message(sys::cef_process_id_t::PID_RENDERER.into(), Some(&mut msg));
    }
}

wrap_frame_handler! {
    pub struct TabFrameHandler {
        tab_id: u64,
        prompts: Arc<crate::prompts::TabPrompts>,
        events: std::sync::mpsc::Sender<crate::Event>,
    }

    impl FrameHandler {
        fn on_frame_attached(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            reattached: ::std::os::raw::c_int,
        ) {
            let Some(frame) = frame else { return };
            if frame.is_main() == 0 {
                return;
            }
            let fid = CefString::from(&frame.identifier()).to_string();
            if reattached != 0 || self.prompts.needs_frame_pid(&fid) {
                ping_renderer_pid(frame);
            }
        }

        fn on_main_frame_changed(
            &self,
            _browser: Option<&mut Browser>,
            _old_frame: Option<&mut Frame>,
            new_frame: Option<&mut Frame>,
        ) {
            let fid = new_frame
                .as_deref()
                .map(|f| CefString::from(&f.identifier()).to_string())
                .filter(|id| !id.is_empty());
            if self.prompts.on_main_frame_changed(fid)
                && let Some(frame) = new_frame
            {
                ping_renderer_pid(frame);
            }
        }

        fn on_frame_destroyed(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>) {
            let Some(frame) = frame else { return };
            let fid = CefString::from(&frame.identifier()).to_string();
            self.prompts.on_frame_destroyed(&fid);
            if frame.is_main() == 0 {
                let _ = self.events.send(crate::Event::WebNav(crate::extensions::web_nav::WebNavSignal {
                    tab_id: self.tab_id,
                    cef_frame_id: fid,
                    parent_cef_id: None,
                    is_main: false,
                    url: String::new(),
                    kind: crate::extensions::web_nav::WebNavKind::FrameDestroyed,
                }));
            }
        }
    }
}

/// `extra_info` for a new browser passed to `cef::browser_host_create_browser_sync`:
/// - `"opencode.print_gated"`: locks `window.print` before any page script (#662-B1).
/// - `"fabushi.fingerprint_json"`: serialized `browser_policy::FingerprintProfileSpec` for early
///   V8 stealth injection inside `HelperRenderProcessHandler::on_context_created`.
pub fn browser_extra_info(
    print_gated: bool,
    fingerprint_json: Option<&str>,
) -> Option<DictionaryValue> {
    let fp = fingerprint_json.filter(|s| !s.is_empty());
    if !print_gated && fp.is_none() {
        return None;
    }
    let dict = cef::dictionary_value_create()?;
    if print_gated {
        dict.set_bool(Some(&CefString::from("opencode.print_gated")), 1);
    }
    if let Some(json) = fp {
        dict.set_string(
            Some(&CefString::from("fabushi.fingerprint_json")),
            Some(&CefString::from(json)),
        );
    }
    Some(dict)
}

/// Pushes an updated serialized `FingerprintProfileSpec` to the tab's renderer process so
/// newly created V8 contexts pick up live `HostMsg::UpdateTabFingerprint` changes.
pub(crate) fn send_update_fingerprint(frame: &Frame, fingerprint_json: &str) {
    if let Some(mut msg) =
        cef::process_message_create(Some(&CefString::from("fabushi.update_fingerprint")))
        && let Some(args) = msg.argument_list()
    {
        args.set_string(0, Some(&CefString::from(fingerprint_json)));
        frame.send_process_message(sys::cef_process_id_t::PID_RENDERER.into(), Some(&mut msg));
    }
}

/// Chrome's own browser commands that remain refused even in opt-in daily-driver mode because
/// the host app owns tab strip, window chrome, fullscreen, omnibox, and task management in OSR mode.
const ALWAYS_REFUSED_COMMANDS: [i32; 20] = [
    34014, 34015, 34016, 34017, // IDC_NEW_TAB, IDC_CLOSE_TAB, IDC_SELECT_NEXT_TAB, IDC_SELECT_PREVIOUS_TAB
    34018, 34019, 34020, 34021, 34022, 34023, 34024, 34025, 34026, // IDC_SELECT_TAB_0..7, IDC_SELECT_LAST_TAB
    34030, // IDC_FULLSCREEN
    39001, // IDC_FOCUS_LOCATION
    40006, // IDC_TASK_MANAGER
    40019, // IDC_HELP_PAGE_VIA_KEYBOARD
    40286, 40287, 40288, // IDC_TASK_MANAGER_SHORTCUT, _CONTEXT_MENU, _MAIN_MENU
];

/// Chrome browser commands refused in hardened mode (default) and on ALL agent-driven / preview
/// tabs, but permitted on non-agent, non-preview human tabs when opt-in daily-driver mode is active:
/// reload, bookmarks, view-source, print (only when `!print_gated`), save page, open file,
/// history, downloads, and DevTools.
const DAILY_DRIVER_ALLOWED_COMMANDS: [i32; 16] = [
    33002, 33007, 33009, // IDC_RELOAD, _BYPASSING_CACHE, _CLEARING_CACHE
    35000, 35002, 35003, 35004, 35007, // IDC_BOOKMARK_THIS_TAB, IDC_VIEW_SOURCE, IDC_PRINT, IDC_SAVE_PAGE, IDC_BASIC_PRINT
    40000, 40004, 40005, 40007, // IDC_OPEN_FILE, IDC_DEV_TOOLS, _CONSOLE, IDC_DEV_TOOLS_DEVICES
    40010, 40012, 40023, 40237, // IDC_SHOW_HISTORY, IDC_SHOW_DOWNLOADS, IDC_DEV_TOOLS_INSPECT, _TOGGLE
];

/// Decides whether CEF's `on_chrome_command` should refuse `command_id`.
///
/// - Default (`daily_driver == false`): refuses all 36 commands (hardened baseline).
/// - Agent-driven or preview tabs (`agent_driven || is_preview`): ALWAYS refuses all 36 commands
///   even when `daily_driver == true`.
/// - Print commands (`35003` / `35007`): ALWAYS refused whenever `print_gated == true` (including
///   tabs that were ever agent-driven or preview).
/// - Non-agent, non-preview human tabs with `daily_driver == true`: permits
///   `DAILY_DRIVER_ALLOWED_COMMANDS` (bookmarks, DevTools, print, save page, view source, reload,
///   history, downloads, open file) while still refusing `ALWAYS_REFUSED_COMMANDS`.
pub fn should_refuse_chrome_command(
    command_id: i32,
    daily_driver: bool,
    is_preview: bool,
    agent_driven: bool,
    print_gated: bool,
) -> bool {
    if ALWAYS_REFUSED_COMMANDS.contains(&command_id) {
        return true;
    }
    if !DAILY_DRIVER_ALLOWED_COMMANDS.contains(&command_id) {
        return false;
    }
    if !daily_driver || is_preview || agent_driven {
        return true;
    }
    if matches!(command_id, 35003 | 35007) && print_gated {
        return true;
    }
    false
}

wrap_command_handler! {
    pub struct TabCommandHandler {
        daily_driver: Arc<std::sync::atomic::AtomicBool>,
        is_preview: bool,
        prompts: Arc<crate::prompts::TabPrompts>,
    }

    impl CommandHandler {
        fn on_chrome_command(
            &self,
            _browser: Option<&mut Browser>,
            command_id: ::std::os::raw::c_int,
            _disposition: WindowOpenDisposition,
        ) -> ::std::os::raw::c_int {
            use std::sync::atomic::Ordering;
            i32::from(should_refuse_chrome_command(
                command_id,
                self.daily_driver.load(Ordering::Acquire),
                self.is_preview,
                self.prompts.agent_driven.load(Ordering::Acquire),
                self.prompts.print_gated.load(Ordering::Acquire),
            ))
        }
    }
}

/// Browser-process verification context for `fabushi.clipboard_write_text` messages mirrored
/// from `HelperRenderProcessHandler` after Blink's own clipboard write resolves.
#[derive(Clone)]
pub(crate) struct TabClipboardMirrorPolicy {
    pub(crate) tab_id: u64,
    pub(crate) isolated: bool,
    pub(crate) context_ready: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) allowed_ext_ids: Arc<std::sync::Mutex<Vec<String>>>,
    pub(crate) ext_clipboard_write_ids: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    pub(crate) out_tx: crate::output::Output,
}

/// Authoritative browser-process verdict for mirroring a renderer-reported clipboard text write
/// to the foreground host OS clipboard (`EngineMsg::CopiedText`).
pub(crate) fn allow_mirrored_clipboard_write(
    is_preview: bool,
    agent_owns_dialogs: bool,
    context_ready: bool,
    isolated: bool,
    frame_url: &str,
    top_url: &str,
    allowed_ext_ids: &[String],
    ext_clipboard_write_ids: &std::collections::HashSet<String>,
) -> bool {
    if is_preview || agent_owns_dialogs || !context_ready {
        return false;
    }
    if crate::extensions::manifest::is_extension_scheme(frame_url) {
        let req_id = crate::extensions::manifest::extension_id_from_url(frame_url);
        let top_id = crate::extensions::manifest::extension_id_from_url(top_url);
        return !isolated
            && req_id.is_some()
            && req_id == top_id
            && req_id.is_some_and(|id| {
                ext_clipboard_write_ids.contains(id)
                    && allowed_ext_ids.iter().any(|allowed| allowed == id)
            });
    }
    let frame_origin = crate::prompts::origin_of(frame_url);
    let top_origin = crate::prompts::origin_of(top_url);
    frame_origin.is_some()
        && frame_origin == top_origin
        && frame_origin
            .as_deref()
            .is_some_and(crate::prompts::is_secure_origin)
}

wrap_client! {
    pub struct SidecarTabClient {
        render: RenderHandler,
        display: DisplayHandler,
        load: LoadHandler,
        request: RequestHandler,
        download: DownloadHandler,
        life_span: LifeSpanHandler,
        jsdialog: JsdialogHandler,
        permission: PermissionHandler,
        dialog: DialogHandler,
        find: FindHandler,
        context_menu: ContextMenuHandler,
        frame_handler: FrameHandler,
        prompts: Arc<crate::prompts::TabPrompts>,
        daily_driver: Arc<std::sync::atomic::AtomicBool>,
        is_preview: bool,
        clipboard_mirror: Option<TabClipboardMirrorPolicy>,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.request.clone())
        }
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.download.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(self.jsdialog.clone())
        }
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(self.permission.clone())
        }
        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(self.dialog.clone())
        }
        fn find_handler(&self) -> Option<FindHandler> {
            Some(self.find.clone())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.context_menu.clone())
        }
        fn frame_handler(&self) -> Option<FrameHandler> {
            Some(self.frame_handler.clone())
        }
        fn command_handler(&self) -> Option<CommandHandler> {
            Some(TabCommandHandler::new(
                self.daily_driver.clone(),
                self.is_preview,
                self.prompts.clone(),
            ))
        }
        fn on_process_message_received(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::from(sys::cef_process_id_t::PID_RENDERER) {
                return 0;
            }
            let (Some(frame), Some(msg)) = (frame, message) else { return 0 };
            let name = CefString::from(&msg.name()).to_string();
            if name == "opencode.renderer_pid" {
                if frame.is_main() == 0 {
                    return 0;
                }
                if let Some(args) = msg.argument_list() {
                    let pid = args.int(0);
                    if pid > 0 {
                        let fid = CefString::from(&frame.identifier()).to_string();
                        let main_id = browser
                            .and_then(|b| b.main_frame())
                            .map(|m| CefString::from(&m.identifier()).to_string());
                        self.prompts.record_frame_pid(fid, pid as u32, main_id.as_deref());
                    }
                }
                return 1;
            }
            if name == crate::helper::CLIPBOARD_WRITE_TEXT_MSG {
                if let Some(policy) = &self.clipboard_mirror
                    && let Some(args) = msg.argument_list()
                    && args.size() > 0
                {
                    let frame_url = CefString::from(&frame.url()).to_string();
                    let top_url = browser
                        .and_then(|b| b.main_frame())
                        .map(|m| CefString::from(&m.url()).to_string())
                        .unwrap_or_default();
                    let allowed_exts = policy.allowed_ext_ids.lock().unwrap().clone();
                    let ext_cw = policy.ext_clipboard_write_ids.lock().unwrap().clone();
                    if allow_mirrored_clipboard_write(
                        self.is_preview,
                        self.prompts.agent_owns_dialogs(),
                        policy.context_ready.load(std::sync::atomic::Ordering::Acquire),
                        policy.isolated,
                        &frame_url,
                        &top_url,
                        &allowed_exts,
                        &ext_cw,
                    ) {
                        let raw = CefString::from(&args.string(0)).to_string();
                        let text = crate::menu_extras::truncate_utf8(
                            &raw,
                            crate::menu_extras::MAX_COPIED_TEXT_BYTES,
                        );
                        if !text.is_empty() {
                            let _ = policy.out_tx.send(crate::wire::EngineMsg::CopiedText {
                                tab_id: policy.tab_id,
                                text,
                            });
                        }
                    }
                }
                return 1;
            }
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardened_mode_refuses_all_36_commands_and_daily_driver_allows_only_human_subset() {
        // Default hardened mode refuses all 36 commands.
        for cmd in ALWAYS_REFUSED_COMMANDS.iter().chain(DAILY_DRIVER_ALLOWED_COMMANDS.iter()) {
            assert!(
                should_refuse_chrome_command(*cmd, false, false, false, false),
                "hardened mode must refuse command {cmd}"
            );
        }

        // Daily-driver human tab allows bookmarks, DevTools, print, save, view-source, reload, etc.
        for cmd in [35000, 35002, 35003, 35004, 35007, 40004, 40005, 40023, 40237, 33002, 40010, 40012] {
            assert!(
                !should_refuse_chrome_command(cmd, true, false, false, false),
                "daily-driver human tab must permit command {cmd}"
            );
        }

        // Host-managed window/tab commands stay refused even in daily-driver mode.
        for cmd in ALWAYS_REFUSED_COMMANDS {
            assert!(
                should_refuse_chrome_command(cmd, true, false, false, false),
                "always-refused command {cmd} must stay blocked in daily-driver mode"
            );
        }

        // Agent-driven and preview tabs stay 100% hardened even when daily_driver is enabled.
        for cmd in DAILY_DRIVER_ALLOWED_COMMANDS {
            assert!(
                should_refuse_chrome_command(cmd, true, false, true, true),
                "agent-driven tab must stay hardened for command {cmd}"
            );
            assert!(
                should_refuse_chrome_command(cmd, true, true, false, true),
                "preview tab must stay hardened for command {cmd}"
            );
        }

        // A tab that was previously agent-driven (`print_gated == true`) still blocks print.
        assert!(should_refuse_chrome_command(35003, true, false, false, true));
        assert!(should_refuse_chrome_command(35007, true, false, false, true));
        assert!(!should_refuse_chrome_command(40004, true, false, false, true));
    }

    #[test]
    fn mirrored_clipboard_write_policy_enforces_human_same_origin_secure_and_ext_rules() {
        let empty_exts: Vec<String> = Vec::new();
        let empty_cw = std::collections::HashSet::new();

        // Human same-origin HTTPS page (e.g. gcloud authcode page) is allowed.
        assert!(allow_mirrored_clipboard_write(
            false,
            false,
            true,
            false,
            "https://sdk.cloud.google.com/applicationdefaultauthcode.html?code=abc",
            "https://sdk.cloud.google.com/applicationdefaultauthcode.html?code=abc",
            &empty_exts,
            &empty_cw,
        ));

        // Loopback HTTP is allowed.
        assert!(allow_mirrored_clipboard_write(
            false,
            false,
            true,
            false,
            "http://127.0.0.1:8080/callback",
            "http://127.0.0.1:8080/callback",
            &empty_exts,
            &empty_cw,
        ));

        // Preview, active agent control, unready context, cross-origin iframe, and plain HTTP are refused.
        assert!(!allow_mirrored_clipboard_write(
            true,
            false,
            true,
            false,
            "https://sdk.cloud.google.com/",
            "https://sdk.cloud.google.com/",
            &empty_exts,
            &empty_cw,
        ));
        assert!(!allow_mirrored_clipboard_write(
            false,
            true,
            true,
            false,
            "https://sdk.cloud.google.com/",
            "https://sdk.cloud.google.com/",
            &empty_exts,
            &empty_cw,
        ));
        assert!(!allow_mirrored_clipboard_write(
            false,
            false,
            false,
            false,
            "https://sdk.cloud.google.com/",
            "https://sdk.cloud.google.com/",
            &empty_exts,
            &empty_cw,
        ));
        assert!(!allow_mirrored_clipboard_write(
            false,
            false,
            true,
            false,
            "https://evil.example.com/frame",
            "https://sdk.cloud.google.com/",
            &empty_exts,
            &empty_cw,
        ));
        assert!(!allow_mirrored_clipboard_write(
            false,
            false,
            true,
            false,
            "http://insecure.example.com/",
            "http://insecure.example.com/",
            &empty_exts,
            &empty_cw,
        ));
    }
}
