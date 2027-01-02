//! Native macOS asynchronous `NSOpenPanel` / `NSSavePanel` sheet bridge for Fabushi's built-in
//! browser (both CEF 156 host-bridged file dialogs and macOS Native `WKWebView`).
//!
//! Pure-Rust filter normalization, default-path splitting, JSON payload serialization, and
//! response parsing are compiled and unit-tested on every platform; the Objective-C FFI call
//! itself is compiled on `#[cfg(target_os = "macos")]`.

use std::path::Path;

use bot_browser::engine::FileDialogKind;
use serde::Serialize;

/// Normalized request payload passed to `fabushi_macos_present_file_dialog` as UTF-8 JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MacFileDialogRequest {
    pub mode: &'static str,
    pub title: String,
    pub directory: String,
    pub suggested_name: String,
    pub can_choose_files: bool,
    pub can_choose_directories: bool,
    pub allows_multiple: bool,
    pub mime_types: Vec<String>,
    pub extensions: Vec<String>,
    pub allow_all_files: bool,
}

/// Normalizes CEF/HTML `<input accept="...">` filter & extension lists into deduplicated
/// `(mime_types, extensions, allow_all_files)` suitable for macOS `UTType` (`allowedContentTypes`).
///
/// Any wildcard (`*/*` or `*`) sets `allow_all_files = true` and clears restrictive filters so
/// users can never be locked out of valid files.
pub fn normalize_accept_filters(
    accept_filters: &[String],
    accept_extensions: &[String],
) -> (Vec<String>, Vec<String>, bool) {
    let mut mime_types = Vec::<String>::new();
    let mut extensions = Vec::<String>::new();

    for raw in accept_filters.iter().chain(accept_extensions.iter()) {
        for token in raw.split([',', ';']) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower == "*/*" || lower == "*" || lower == ".*" || lower == "*.*" {
                return (Vec::new(), Vec::new(), true);
            }
            if lower.contains('/') {
                let canonical = match lower.as_str() {
                    "image/jpg" => "image/jpeg",
                    "audio/mp3" => "audio/mpeg",
                    "application/x-zip-compressed" => "application/zip",
                    other => other,
                };
                if !mime_types.iter().any(|m| m == canonical) {
                    mime_types.push(canonical.to_owned());
                }
                continue;
            }
            let cleaned_ext = lower
                .trim_start_matches('*')
                .trim_start_matches('.')
                .trim();
            if cleaned_ext.is_empty() || cleaned_ext == "*" {
                return (Vec::new(), Vec::new(), true);
            }
            if cleaned_ext
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'_'))
                && !extensions.contains(&cleaned_ext.to_owned())
            {
                extensions.push(cleaned_ext.to_owned());
            }
        }
    }

    let allow_all = mime_types.is_empty() && extensions.is_empty();
    (mime_types, extensions, allow_all)
}

/// Splits an optional default path into `(directory, suggested_name)` using pure string/path
/// semantics (ZERO main-thread filesystem I/O).
pub fn split_default_file_path(mode: FileDialogKind, raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    if mode == FileDialogKind::OpenFolder {
        return (trimmed.to_owned(), String::new());
    }
    let has_sep = trimmed.contains('/') || trimmed.contains('\\');
    if !has_sep {
        if mode == FileDialogKind::Save {
            return (String::new(), trimmed.to_owned());
        }
        return (String::new(), String::new());
    }
    if trimmed.ends_with('/') || trimmed.ends_with('\\') {
        return (trimmed.to_owned(), String::new());
    }
    let path = Path::new(trimmed);
    let dir = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = if mode == FileDialogKind::Save {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };
    (dir, name)
}

/// Builds a normalized [`MacFileDialogRequest`] from CEF `FileDialogRequest` parameters.
pub fn build_cef_file_dialog_request(
    mode: FileDialogKind,
    title: &str,
    default_file_path: &str,
    accept_filters: &[String],
    accept_extensions: &[String],
) -> MacFileDialogRequest {
    let (directory, suggested_name) = split_default_file_path(mode, default_file_path);
    let (mime_types, extensions, allow_all_files) = if mode == FileDialogKind::OpenFolder {
        (Vec::new(), Vec::new(), true)
    } else {
        normalize_accept_filters(accept_filters, accept_extensions)
    };
    let (mode_str, can_choose_files, can_choose_directories, allows_multiple) = match mode {
        FileDialogKind::Open => ("open", true, false, false),
        FileDialogKind::OpenMultiple => ("open_multiple", true, false, true),
        FileDialogKind::OpenFolder => ("open_folder", false, true, false),
        FileDialogKind::Save => ("save", false, false, false),
    };
    MacFileDialogRequest {
        mode: mode_str,
        title: title.trim().to_owned(),
        directory,
        suggested_name,
        can_choose_files,
        can_choose_directories,
        allows_multiple,
        mime_types,
        extensions,
        allow_all_files,
    }
}

/// Builds a normalized [`MacFileDialogRequest`] for macOS `WKWebView` `runOpenPanelWithParameters`.
pub fn build_wkwebview_open_panel_request(
    allow_multiple: bool,
    allow_directories: bool,
) -> MacFileDialogRequest {
    MacFileDialogRequest {
        mode: if allow_directories {
            "open_folder"
        } else if allow_multiple {
            "open_multiple"
        } else {
            "open"
        },
        title: String::new(),
        directory: String::new(),
        suggested_name: String::new(),
        can_choose_files: !allow_directories,
        can_choose_directories: allow_directories,
        allows_multiple: allow_multiple,
        mime_types: Vec::new(),
        extensions: Vec::new(),
        allow_all_files: true,
    }
}

/// Parses the JSON path array returned by `fabushi_macos_present_file_dialog`.
pub fn parse_macos_file_dialog_paths_json(accepted: bool, raw_json: Option<&str>) -> Option<Vec<String>> {
    if !accepted {
        return None;
    }
    let json = raw_json?.trim();
    if json.is_empty() {
        return None;
    }
    let parsed: Vec<String> = serde_json::from_str(json).ok()?;
    let paths: Vec<String> = parsed
        .into_iter()
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    (!paths.is_empty()).then_some(paths)
}

#[cfg(target_os = "macos")]
mod native_file_dialog_ffi {
    use super::parse_macos_file_dialog_paths_json;
    use std::ffi::{CStr, CString, c_char, c_void};

    type FabushiFileDialogCallback =
        extern "C" fn(userdata: *mut c_void, accepted: i32, paths_json_utf8: *const c_char);

    unsafe extern "C" {
        fn fabushi_macos_present_file_dialog(
            request_json_utf8: *const c_char,
            callback: FabushiFileDialogCallback,
            userdata: *mut c_void,
        );
    }

    extern "C" fn dialog_trampoline(
        userdata: *mut c_void,
        accepted: i32,
        paths_json_utf8: *const c_char,
    ) {
        if userdata.is_null() {
            return;
        }
        let raw_json = if paths_json_utf8.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(paths_json_utf8) }.to_str().ok()
        };
        let result = parse_macos_file_dialog_paths_json(accepted != 0, raw_json);
        let boxed: Box<Box<dyn FnOnce(Option<Vec<String>>) + Send>> =
            unsafe { Box::from_raw(userdata.cast()) };
        (*boxed)(result);
    }

    pub fn present_async(
        request_json: &str,
        on_done: Box<dyn FnOnce(Option<Vec<String>>) + Send>,
    ) {
        let Ok(c_req) = CString::new(request_json) else {
            on_done(None);
            return;
        };
        let userdata = Box::into_raw(Box::new(on_done)).cast::<c_void>();
        unsafe {
            fabushi_macos_present_file_dialog(c_req.as_ptr(), dialog_trampoline, userdata);
        }
    }
}

/// Presents a non-blocking native macOS `NSOpenPanel` / `NSSavePanel` sheet anchored to Fabushi's
/// active window and invokes `on_done` exactly once with `Some(paths)` or `None` on cancel.
pub fn present_macos_file_dialog_async<F>(request: MacFileDialogRequest, on_done: F)
where
    F: FnOnce(Option<Vec<String>>) + Send + 'static,
{
    #[cfg(target_os = "macos")]
    {
        let Ok(json) = serde_json::to_string(&request) else {
            on_done(None);
            return;
        };
        native_file_dialog_ffi::present_async(&json, Box::new(on_done));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = request;
        on_done(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_accept_filters_splits_mimes_and_extensions_and_honors_wildcards() {
        let (mimes, exts, allow_all) = normalize_accept_filters(
            &["image/*, .PNG".into(), "application/pdf".into()],
            &[".jpg;*.jpeg; .webp".into()],
        );
        assert!(!allow_all);
        assert_eq!(mimes, vec!["image/*", "application/pdf"]);
        assert_eq!(exts, vec!["png", "jpg", "jpeg", "webp"]);

        // Wildcard opens up all files so the user is never locked out.
        let (mimes_all, exts_all, is_all) =
            normalize_accept_filters(&["image/*".into(), "*/*".into()], &[]);
        assert!(is_all);
        assert!(mimes_all.is_empty());
        assert!(exts_all.is_empty());

        // Empty lists also allow all files.
        let (_, _, empty_all) = normalize_accept_filters(&[], &[]);
        assert!(empty_all);
    }

    #[test]
    fn build_cef_and_wkwebview_file_dialog_requests_map_modes_and_paths_cleanly() {
        let open_req = build_cef_file_dialog_request(
            FileDialogKind::OpenMultiple,
            "Upload media",
            "/Users/demo/Pictures/photo.png",
            &["image/*".into()],
            &[".heic".into()],
        );
        assert_eq!(open_req.mode, "open_multiple");
        assert!(open_req.can_choose_files);
        assert!(!open_req.can_choose_directories);
        assert!(open_req.allows_multiple);
        assert_eq!(open_req.directory, "/Users/demo/Pictures");
        assert_eq!(open_req.suggested_name, "");
        assert!(!open_req.allow_all_files);
        assert_eq!(open_req.mime_types, vec!["image/*"]);
        assert_eq!(open_req.extensions, vec!["heic"]);

        let folder_req = build_cef_file_dialog_request(
            FileDialogKind::OpenFolder,
            "",
            "/Users/demo/Documents",
            &["image/*".into()],
            &[],
        );
        assert_eq!(folder_req.mode, "open_folder");
        assert!(!folder_req.can_choose_files);
        assert!(folder_req.can_choose_directories);
        assert!(folder_req.allow_all_files);
        assert_eq!(folder_req.directory, "/Users/demo/Documents");

        let save_req = build_cef_file_dialog_request(
            FileDialogKind::Save,
            "Save report",
            "/Users/demo/Downloads/report.pdf",
            &["application/pdf".into()],
            &[],
        );
        assert_eq!(save_req.mode, "save");
        assert_eq!(save_req.directory, "/Users/demo/Downloads");
        assert_eq!(save_req.suggested_name, "report.pdf");

        let save_name_only = build_cef_file_dialog_request(
            FileDialogKind::Save,
            "",
            "export.csv",
            &[".csv".into()],
            &[],
        );
        assert_eq!(save_name_only.directory, "");
        assert_eq!(save_name_only.suggested_name, "export.csv");

        let wk_dir = build_wkwebview_open_panel_request(true, true);
        assert_eq!(wk_dir.mode, "open_folder");
        assert!(!wk_dir.can_choose_files);
        assert!(wk_dir.can_choose_directories);
        assert!(wk_dir.allows_multiple);
        assert!(wk_dir.allow_all_files);
    }

    #[test]
    fn parse_macos_file_dialog_paths_json_handles_ok_cancel_and_empty() {
        assert_eq!(
            parse_macos_file_dialog_paths_json(true, Some(r#"["/tmp/a.png","/tmp/b.pdf"]"#)),
            Some(vec!["/tmp/a.png".into(), "/tmp/b.pdf".into()])
        );
        assert_eq!(parse_macos_file_dialog_paths_json(false, Some(r#"["/tmp/a.png"]"#)), None);
        assert_eq!(parse_macos_file_dialog_paths_json(true, Some("[]")), None);
        assert_eq!(parse_macos_file_dialog_paths_json(true, None), None);
    }
}
