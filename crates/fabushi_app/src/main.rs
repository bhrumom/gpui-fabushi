#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

use tracing_subscriber::EnvFilter;

/// Returns `Some(cli_args)` when the multi-call binary is invoked in CLI mode:
/// - via an explicit leading `--fabushi-cli` flag (used by the Windows console launcher shim
///   `bin\fabushi.exe` so `Fabushi.exe` always launches the GUI when opened directly),
/// - via an explicit CLI alias basename (`fabushi-cli` or `gpui-telegram-cli`), or
/// - on Unix (macOS/Linux), via a lowercase `fabushi` executable/symlink basename
///   (e.g. `/usr/local/bin/fabushi -> /Applications/Fabushi.app/Contents/MacOS/gpui_telegram_desktop`).
fn detect_cli_dispatch(args: &[String]) -> Option<Vec<String>> {
    detect_cli_dispatch_for(args, cfg!(windows))
}

fn detect_cli_dispatch_for(args: &[String], is_windows: bool) -> Option<Vec<String>> {
    if args.get(1).map(String::as_str) == Some("--fabushi-cli") {
        return Some(args.iter().skip(2).cloned().collect());
    }
    if let Some(arg0) = args.first() {
        let filename = arg0
            .rsplit(|c| c == '/' || c == '\\')
            .next()
            .unwrap_or(arg0);
        let lower = filename.to_ascii_lowercase();
        let lower_stem = lower.strip_suffix(".exe").unwrap_or(&lower);
        if matches!(lower_stem, "fabushi-cli" | "gpui-telegram-cli") {
            return Some(args.iter().skip(1).cloned().collect());
        }
        if !is_windows && filename == "fabushi" {
            return Some(args.iter().skip(1).cloned().collect());
        }
    }
    None
}

/// On Windows release builds, `Fabushi.exe` uses `windows_subsystem = "windows"` so GUI launches
/// never flash a console window. When invoked in CLI mode (e.g. via the lightweight console shim
/// `bin\fabushi.exe`), attach to the parent console if any standard stream is missing while
/// preserving any redirected pipe or file handles (`fabushi ... | ...` or `> out.txt`).
#[cfg(windows)]
fn ensure_windows_cli_console() {
    type Handle = *mut core::ffi::c_void;
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    const FILE_TYPE_UNKNOWN: u32 = 0x0000;
    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;

    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> Handle;
        fn SetStdHandle(n_std_handle: u32, h_handle: Handle) -> i32;
        fn GetFileType(h_file: Handle) -> u32;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    unsafe {
        let is_valid = |h: Handle| -> bool {
            !h.is_null() && h != INVALID_HANDLE_VALUE && GetFileType(h) != FILE_TYPE_UNKNOWN
        };
        let saved_in = GetStdHandle(STD_INPUT_HANDLE);
        let saved_out = GetStdHandle(STD_OUTPUT_HANDLE);
        let saved_err = GetStdHandle(STD_ERROR_HANDLE);
        let in_ok = is_valid(saved_in);
        let out_ok = is_valid(saved_out);
        let err_ok = is_valid(saved_err);

        if !(in_ok && out_ok && err_ok) && AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
            if in_ok {
                let _ = SetStdHandle(STD_INPUT_HANDLE, saved_in);
            }
            if out_ok {
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, saved_out);
            }
            if err_ok {
                let _ = SetStdHandle(STD_ERROR_HANDLE, saved_err);
            }
        }
    }
}

fn run_cli_mode(cli_args: &[String]) -> ! {
    #[cfg(windows)]
    ensure_windows_cli_console();

    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .try_init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to initialize Tokio runtime for Fabushi CLI");

    let exit_code = rt.block_on(async {
        match gpui_telegram_cli::run_cli_with_args_outcome(cli_args).await {
            Ok(outcome) => {
                if !outcome.stdout.is_empty() {
                    if outcome.stdout.ends_with('\n') {
                        print!("{}", outcome.stdout);
                    } else {
                        println!("{}", outcome.stdout);
                    }
                }
                outcome.exit_code
            }
            Err(err) => {
                let err_json = serde_json::to_string_pretty(&err.to_json())
                    .unwrap_or_else(|_| err.to_string());
                eprintln!("{err_json}");
                err.exit_code()
            }
        }
    });

    std::process::exit(exit_code);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(cli_args) = detect_cli_dispatch(&args) {
        run_cli_mode(&cli_args);
    }

    gpui_telegram_desktop::run_desktop_gui();
}

#[cfg(test)]
mod tests {
    use super::detect_cli_dispatch_for;

    #[test]
    fn dispatches_cli_when_invoked_via_fabushi_symlink_on_unix() {
        let args = vec![
            "/usr/local/bin/fabushi".to_string(),
            "--version".to_string(),
        ];
        assert_eq!(
            detect_cli_dispatch_for(&args, false),
            Some(vec!["--version".to_string()])
        );
    }

    #[test]
    fn dispatches_cli_when_invoked_via_gpui_telegram_cli_alias() {
        let args = vec![
            "gpui-telegram-cli.exe".to_string(),
            "openbot".to_string(),
            "agent".to_string(),
            "list".to_string(),
        ];
        assert_eq!(
            detect_cli_dispatch_for(&args, true),
            Some(vec![
                "openbot".to_string(),
                "agent".to_string(),
                "list".to_string()
            ])
        );
        assert_eq!(
            detect_cli_dispatch_for(&args, false),
            Some(vec![
                "openbot".to_string(),
                "agent".to_string(),
                "list".to_string()
            ])
        );
    }

    #[test]
    fn dispatches_cli_when_explicit_flag_passed() {
        let args = vec![
            "C:\\Program Files\\Fabushi\\Fabushi.exe".to_string(),
            "--fabushi-cli".to_string(),
            "device".to_string(),
            "list".to_string(),
        ];
        assert_eq!(
            detect_cli_dispatch_for(&args, true),
            Some(vec!["device".to_string(), "list".to_string()])
        );
    }

    #[test]
    fn launches_gui_for_desktop_executable_invocations() {
        let gui_launch = vec![
            "/Applications/Fabushi.app/Contents/MacOS/gpui_telegram_desktop".to_string(),
        ];
        assert_eq!(detect_cli_dispatch_for(&gui_launch, false), None);

        let desktop_version = vec![
            "/Applications/Fabushi.app/Contents/MacOS/gpui_telegram_desktop".to_string(),
            "--version".to_string(),
        ];
        assert_eq!(detect_cli_dispatch_for(&desktop_version, false), None);

        let win_gui = vec!["C:\\Program Files\\Fabushi\\Fabushi.exe".to_string()];
        assert_eq!(detect_cli_dispatch_for(&win_gui, true), None);
        assert_eq!(detect_cli_dispatch_for(&win_gui, false), None);

        let win_gui_lower = vec!["fabushi.exe".to_string()];
        assert_eq!(detect_cli_dispatch_for(&win_gui_lower, true), None);
    }
}
