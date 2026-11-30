//! Lightweight zero-dependency console launcher for `fabushi` CLI.
//!
//! Packaged as `bin\fabushi.exe` alongside `Fabushi.exe` on Windows so terminal users get
//! synchronous console I/O without duplicating the 35 MB OpenBot/desktop runtime binary.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn resolve_desktop_executable(shim_exe: &Path) -> Option<PathBuf> {
    let dir = shim_exe.parent()?;
    let mut candidates: Vec<PathBuf> = Vec::new();

    if cfg!(windows) {
        candidates.push(dir.join("..").join("Fabushi.exe"));
        candidates.push(dir.join("..").join("gpui_telegram_desktop.exe"));
        candidates.push(dir.join("Fabushi.exe"));
        candidates.push(dir.join("gpui_telegram_desktop.exe"));
    } else {
        candidates.push(dir.join("..").join("MacOS").join("gpui_telegram_desktop"));
        candidates.push(dir.join("..").join("gpui_telegram_desktop"));
        candidates.push(dir.join("gpui_telegram_desktop"));
    }

    for cand in candidates {
        if cand.is_file() {
            return Some(cand.canonicalize().unwrap_or(cand));
        }
    }
    None
}

fn main() {
    let Ok(self_exe) = std::env::current_exe() else {
        eprintln!("fabushi: unable to determine current executable path");
        std::process::exit(1);
    };

    let Some(desktop_exe) = resolve_desktop_executable(&self_exe) else {
        eprintln!(
            "fabushi: could not locate Fabushi desktop executable relative to {}",
            self_exe.display()
        );
        std::process::exit(1);
    };

    let mut args: Vec<OsString> = Vec::new();
    args.push(OsString::from("--fabushi-cli"));
    args.extend(std::env::args_os().skip(1));

    match Command::new(&desktop_exe)
        .args(&args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
    {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(err) => {
            eprintln!(
                "fabushi: failed to invoke {}: {err}",
                desktop_exe.display()
            );
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_desktop_executable;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn resolves_parent_desktop_executable() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("fabushi_cli_shim_test_{nonce}"));
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();

        let desktop_name = if cfg!(windows) {
            "Fabushi.exe"
        } else {
            "gpui_telegram_desktop"
        };
        let desktop_path = root.join(desktop_name);
        fs::write(&desktop_path, b"stub").unwrap();

        let shim_path = bin_dir.join(if cfg!(windows) {
            "fabushi.exe"
        } else {
            "fabushi"
        });
        fs::write(&shim_path, b"shim").unwrap();

        let resolved = resolve_desktop_executable(&shim_path).expect("should find desktop exe");
        assert_eq!(resolved, desktop_path.canonicalize().unwrap());

        let _ = fs::remove_dir_all(&root);
    }
}
