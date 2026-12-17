//! Agent file handlers for `experimental.browser` v4: confined `UploadFiles` and `DropFiles`.
//!
//! Security boundary:
//! - Both refuse extension surfaces (`engine::tab_is_extension_surface`), as `TypedCdpCall` does.
//! - `UploadFiles` and `DropFiles` verify every path is a regular file strictly inside the
//!   marker-guarded `<profile>/opencode-page-uploads/<tab_id>/` staging directory (`<= 8` files,
//!   `<= 2 GiB` per file / `<= 4 GiB` total via `browser_policy::MAX_BROWSER_DISK_UPLOAD_*`,
//!   canonical symlink-free check across all nested components) before invoking Chromium's
//!   `DOM.setFileInputFiles` or `Input.dispatchDragEvent`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};

use cef::ImplBrowserHost;
use serde_json::{Value, json};

use crate::engine::ManagedTab;
use crate::frame_authority::Reach;
use crate::handlers::CdpPending;
use crate::output::Output;
use crate::wire::EngineMsg;

pub const UPLOADS_DIR: &str = "opencode-page-uploads";
pub const UPLOADS_MARKER: &str = ".opencode-page-uploads";
const MAX_UPLOAD_FILES: usize = browser_policy::MAX_UPLOAD_FILES_PER_CALL;
const MAX_UPLOAD_FILE_BYTES: u64 = browser_policy::MAX_BROWSER_DISK_UPLOAD_FILE_BYTES;
const MAX_UPLOAD_BYTES: u64 = browser_policy::MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES;

fn is_owned_uploads_root(root: &Path) -> bool {
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return false;
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return false;
    }
    let Ok(marker_meta) = std::fs::symlink_metadata(root.join(UPLOADS_MARKER)) else {
        return false;
    };
    !marker_meta.file_type().is_symlink() && marker_meta.is_file()
}

pub fn remove_owned_uploads(profile_dir: &Path) {
    let root = profile_dir.join(UPLOADS_DIR);
    if is_owned_uploads_root(&root) {
        let _ = std::fs::remove_dir_all(root);
    }
}

/// Reaps any crash-leftover staged uploads under `profile_dir/opencode-page-uploads/` and
/// immediately establishes the private owned staging root with its `.opencode-page-uploads`
/// ownership marker BEFORE the engine prints `"listening\n"` and accepts host IPC.
pub fn prepare_owned_uploads_root(profile_dir: &Path) -> Result<PathBuf, String> {
    remove_owned_uploads(profile_dir);
    let root = profile_dir.join(UPLOADS_DIR);
    if let Ok(meta) = std::fs::symlink_metadata(&root) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Upload staging root is not a regular directory.".into());
        }
        let has_entries = std::fs::read_dir(&root)
            .map_err(|e| format!("Failed inspecting existing upload staging root: {e}"))?
            .next()
            .is_some();
        if has_entries {
            return Err(
                "Refusing to adopt pre-existing non-empty upload staging directory without ownership marker."
                    .into(),
            );
        }
    } else {
        std::fs::create_dir_all(&root)
            .map_err(|e| format!("Failed creating upload staging root: {e}"))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Failed setting 0o700 permissions on upload staging root: {e}"))?;
    }
    let marker = root.join(UPLOADS_MARKER);
    if let Ok(meta) = std::fs::symlink_metadata(&marker) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Upload staging ownership marker is not a regular file.".into());
        }
    } else {
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&marker)
                .map_err(|e| format!("Failed creating upload staging ownership marker: {e}"))?;
            f.write_all(b"opencode-page-uploads\n")
                .map_err(|e| format!("Failed writing upload staging ownership marker: {e}"))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&marker, b"opencode-page-uploads\n")
                .map_err(|e| format!("Failed writing upload staging ownership marker: {e}"))?;
        }
    }
    Ok(root)
}

pub fn remove_tab_uploads(profile_dir: &Path, tab_id: u64) {
    let root = profile_dir.join(UPLOADS_DIR);
    if is_owned_uploads_root(&root) {
        let _ = std::fs::remove_dir_all(root.join(tab_id.to_string()));
    }
}

#[allow(clippy::too_many_arguments)]
pub fn handle_upload_files(
    t: &ManagedTab,
    permissions: &crate::permissions::PermissionTracker,
    profile_dir: &Path,
    tab_id: u64,
    request_id: u64,
    not_ready_reason: Option<&str>,
    backend_node_id: i64,
    files: &[String],
    session_id: Option<String>,
    frame_id: Option<String>,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
) {
    if let Some(reason) = not_ready_reason {
        send_err(out_tx, tab_id, request_id, reason);
        return;
    }
    if crate::engine::classify_surface(Some(&t.browser), t.is_popup, &t.snap, &t.prompts, &t.cdp_ledger)
        != crate::engine::Surface::Clean
    {
        send_err(out_tx, tab_id, request_id, "Agent browser tools cannot upload files into extension pages or tabs with extension frames.");
        return;
    }
    let reach = t.cdp_ledger.lock().unwrap().reach("DOM.setFileInputFiles", session_id.as_deref(), frame_id.as_deref(), &json!({ "backendNodeId": backend_node_id }));
    if crate::cdp_ledger::grant_gated(t) && crate::cdp_ledger::granted_origin(t, permissions, &reach).is_some() {
        send_err(out_tx, tab_id, request_id, crate::permissions::INHERITED_PERMISSION_MSG);
        return;
    }
    if session_id.is_some() || frame_id.is_some() {
        if let Err(err) = t.cdp_ledger.lock().unwrap().check_upload_target(session_id.as_deref(), frame_id.as_deref()) {
            send_err(out_tx, tab_id, request_id, &err);
            return;
        }
    }
    let verified = match verify_upload_paths(profile_dir, tab_id, files) {
        Ok(paths) => paths,
        Err(err) => {
            send_err(out_tx, tab_id, request_id, &err);
            return;
        }
    };
    dispatch_cdp(
        t,
        tab_id,
        request_id,
        "DOM.setFileInputFiles",
        json!({ "backendNodeId": backend_node_id, "files": verified }),
        session_id,
        reach,
        next_cdp_id,
        out_tx,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn handle_drop_files(
    t: &ManagedTab,
    permissions: &crate::permissions::PermissionTracker,
    profile_dir: &Path,
    tab_id: u64,
    request_id: u64,
    not_ready_reason: Option<&str>,
    x: f64,
    y: f64,
    files: &[String],
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
) {
    if let Some(reason) = not_ready_reason {
        send_err(out_tx, tab_id, request_id, reason);
        return;
    }
    if crate::engine::classify_surface(Some(&t.browser), t.is_popup, &t.snap, &t.prompts, &t.cdp_ledger)
        != crate::engine::Surface::Clean
    {
        send_err(out_tx, tab_id, request_id, "Agent browser tools cannot drop files onto extension pages or tabs with extension frames.");
        return;
    }
    if crate::cdp_ledger::grant_gated(t)
        && crate::cdp_ledger::granted_origin(t, permissions, &Reach::WholeTab).is_some()
    {
        send_err(out_tx, tab_id, request_id, crate::permissions::INHERITED_PERMISSION_MSG);
        return;
    }
    let verified = match verify_upload_paths(profile_dir, tab_id, files) {
        Ok(paths) => paths,
        Err(err) => {
            send_err(out_tx, tab_id, request_id, &err);
            return;
        }
    };
    if t.prompts.is_covered() {
        send_err(
            out_tx,
            tab_id,
            request_id,
            "The user is answering a prompt over this page. Wait for them, or use another tab; no input was sent.",
        );
        return;
    }
    let drag_data = json!({ "items": [], "files": verified, "dragOperationsMask": 1 });
    // Route all 3 `Input.dispatchDragEvent` steps through the serialized `InputGuard` atomically
    // so `DropFiles` gets the exact same hit-test, frame-owner, scroll-offset, emulation-scale,
    // inherited-grant, and prompt-cover enforcement as `TypedCdpCall` (`chromium.ts:2025-2034`;
    // READER-12 Blocker #3 + Round-2 Should-Fix #4).
    t.cdp_ledger.lock().unwrap().app_attached = true;
    let enqueued = {
        let mut g = t.input_guard.lock().unwrap();
        let group_id = g.alloc_group_id();
        let calls = [
            ("dragEnter", true),
            ("dragOver", true),
            ("drop", false),
        ]
        .into_iter()
        .map(|(kind, silent)| crate::input_guard::InputCall {
            request_id,
            method: "Input.dispatchDragEvent".into(),
            params: json!({ "type": kind, "x": x, "y": y, "data": drag_data }),
            silent,
            group_id,
        })
        .collect();
        g.enqueue_group(calls)
    };
    if let Err(msg) = enqueued {
        send_err(out_tx, tab_id, request_id, msg);
        return;
    }
    crate::input_guard::pump(
        tab_id,
        &t.input_guard,
        &t.browser,
        &t.host,
        t.is_popup,
        t.isolated,
        t.preview.is_some(),
        &t.snap,
        &t.prompts,
        permissions,
        &t.cdp_ledger,
        &t.emulation_scale,
        &t.cdp_id_map,
        next_cdp_id,
        out_tx,
    );
}

fn verify_no_symlink_ancestors(root: &Path, leaf: &Path) -> Result<(), String> {
    let mut cur = leaf.parent();
    while let Some(dir) = cur {
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|_| "Staged upload parent directory does not exist.".to_owned())?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(
                "Upload file path traverses a symlink or non-directory inside staging.".into(),
            );
        }
        if let Ok(canon) = std::fs::canonicalize(dir)
            && canon == root
        {
            return Ok(());
        }
        cur = dir.parent();
    }
    Err("Upload file path escapes the tab's confined staging directory.".into())
}

fn verify_upload_paths(profile_dir: &Path, tab_id: u64, files: &[String]) -> Result<Vec<String>, String> {
    if files.is_empty() || files.len() > MAX_UPLOAD_FILES {
        return Err(format!("Expected 1..={MAX_UPLOAD_FILES} staged upload files."));
    }
    let uploads_root = profile_dir.join(UPLOADS_DIR);
    let root_meta = std::fs::symlink_metadata(&uploads_root)
        .map_err(|_| "Upload staging directory is missing its ownership marker.".to_owned())?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err("Upload staging directory is not a regular directory.".into());
    }
    let marker_meta = std::fs::symlink_metadata(uploads_root.join(UPLOADS_MARKER))
        .map_err(|_| "Upload staging directory is missing its ownership marker.".to_owned())?;
    if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
        return Err("Upload staging ownership marker is not a regular file.".into());
    }
    let canonical_root = std::fs::canonicalize(&uploads_root)
        .map_err(|_| "Could not canonicalize upload staging root.".to_owned())?;
    let tab_dir = uploads_root.join(tab_id.to_string());
    let tab_meta = std::fs::symlink_metadata(&tab_dir)
        .map_err(|_| "Tab upload staging directory does not exist.".to_owned())?;
    if tab_meta.file_type().is_symlink() || !tab_meta.is_dir() {
        return Err("Tab upload staging directory is not a regular directory.".into());
    }
    let canonical_tab = std::fs::canonicalize(&tab_dir)
        .map_err(|_| "Tab upload staging directory does not exist.".to_owned())?;
    if !canonical_tab.starts_with(&canonical_root) {
        return Err("Tab upload staging directory escapes the confined staging root.".into());
    }
    let mut total_bytes = 0u64;
    let mut out = Vec::with_capacity(files.len());
    for raw in files {
        let p = PathBuf::from(raw);
        let meta = std::fs::symlink_metadata(&p)
            .map_err(|_| "Staged upload file does not exist.".to_owned())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Staged upload path must be a regular file, not a symlink or directory.".into());
        }
        let canon = std::fs::canonicalize(&p)
            .map_err(|_| "Could not canonicalize staged upload path.".to_owned())?;
        if !canon.starts_with(&canonical_tab) {
            return Err("Upload file path escapes the tab's confined staging directory.".into());
        }
        verify_no_symlink_ancestors(&canonical_tab, &p)?;
        let file_bytes = meta.len();
        if file_bytes > MAX_UPLOAD_FILE_BYTES {
            return Err(format!(
                "Staged upload file exceeds the {} MiB single-file limit.",
                MAX_UPLOAD_FILE_BYTES / (1024 * 1024)
            ));
        }
        total_bytes = total_bytes.saturating_add(file_bytes);
        if total_bytes > MAX_UPLOAD_BYTES {
            return Err(format!(
                "Staged upload files exceed the {} MiB total transfer limit.",
                MAX_UPLOAD_BYTES / (1024 * 1024)
            ));
        }
        out.push(canon.to_string_lossy().into_owned());
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_cdp(
    t: &ManagedTab,
    tab_id: u64,
    request_id: u64,
    method: &str,
    params: Value,
    session_id: Option<String>,
    reach: Reach,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
) {
    let msg_id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
    // Checked against inherited grants again at reply time (`TabCdpObserver::refuse_reply`).
    let reach = Some(reach);
    t.cdp_id_map.lock().unwrap().insert(msg_id, CdpPending::Raw { request_id, max_bytes: 64 * 1024, typed: None, reach, is_tracing_start: false });
    let mut payload = json!({
        "id": msg_id,
        "method": method,
        "params": params,
    });
    if let Some(sid) = session_id {
        payload["sessionId"] = Value::String(sid);
    }
    let raw = payload.to_string();
    if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
        t.cdp_id_map.lock().unwrap().remove(&msg_id);
        send_err(out_tx, tab_id, request_id, "send_dev_tools_message rejected");
    }
}

fn send_err(out_tx: &Output, tab_id: u64, request_id: u64, msg: &str) {
    let _ = out_tx.send(EngineMsg::CdpResponse {
        tab_id,
        request_id,
        ok: false,
        result: json!({ "message": msg }),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempProfileDir(PathBuf);

    impl TempProfileDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "browser_engine_agent_test_{label}_{}_{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let tab_dir = root.join(UPLOADS_DIR).join("42");
            std::fs::create_dir_all(&tab_dir).expect("create staging dir");
            std::fs::write(root.join(UPLOADS_DIR).join(UPLOADS_MARKER), b"ok\n")
                .expect("write marker");
            Self(root)
        }

        fn tab_dir(&self) -> PathBuf {
            self.0.join(UPLOADS_DIR).join("42")
        }
    }

    impl Drop for TempProfileDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn upload_limits_align_with_browser_policy_disk_constants() {
        assert_eq!(MAX_UPLOAD_FILES, browser_policy::MAX_UPLOAD_FILES_PER_CALL);
        assert_eq!(
            MAX_UPLOAD_FILE_BYTES,
            browser_policy::MAX_BROWSER_DISK_UPLOAD_FILE_BYTES
        );
        assert_eq!(
            MAX_UPLOAD_BYTES,
            browser_policy::MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES
        );
        assert_eq!(MAX_UPLOAD_FILE_BYTES, 2 * 1024 * 1024 * 1024);
        assert_eq!(MAX_UPLOAD_BYTES, 4 * 1024 * 1024 * 1024);
    }

    #[test]
    fn prepare_owned_uploads_root_reaps_leftovers_and_creates_marker() {
        let profile = TempProfileDir::new("prepare_root");
        let stale = profile.tab_dir().join("stale.mp4");
        std::fs::write(&stale, b"stale").expect("write stale file");

        let root = prepare_owned_uploads_root(&profile.0).expect("prepare owned uploads root");
        assert_eq!(root, profile.0.join(UPLOADS_DIR));
        assert!(!stale.exists(), "stale upload files must be reaped");
        assert!(
            is_owned_uploads_root(&root),
            "prepared uploads root must hold a regular non-symlink ownership marker"
        );
    }

    #[test]
    fn verify_upload_paths_allows_large_nested_video_files_and_rejects_above_disk_limit() {
        let profile = TempProfileDir::new("size_limit");
        let slot_dir = profile.tab_dir().join("req552").join("0");
        std::fs::create_dir_all(&slot_dir).expect("create nested req/slot dir");
        let large_mp4 = slot_dir.join("what_is_karma.mp4");
        let file = std::fs::File::create(&large_mp4).expect("create 120 MiB sparse file");
        file.set_len(120 * 1024 * 1024).expect("set 120 MiB len");
        drop(file);

        let ok = verify_upload_paths(&profile.0, 42, &[large_mp4.to_string_lossy().into_owned()])
            .expect("120 MiB disk-streamed upload must succeed under 2 GiB policy");
        assert_eq!(ok.len(), 1);
        assert_eq!(
            Path::new(&ok[0]).file_name().and_then(|n| n.to_str()),
            Some("what_is_karma.mp4"),
            "original filename must be preserved without synthetic req prefix"
        );

        let too_big = slot_dir.join("over_limit.bin");
        let big = std::fs::File::create(&too_big).expect("create >2 GiB sparse file");
        big.set_len(browser_policy::MAX_BROWSER_DISK_UPLOAD_FILE_BYTES + 1)
            .expect("set >2 GiB len");
        drop(big);

        let err = verify_upload_paths(&profile.0, 42, &[too_big.to_string_lossy().into_owned()])
            .expect_err("upload above MAX_BROWSER_DISK_UPLOAD_FILE_BYTES must fail");
        assert!(err.contains("2048 MiB"), "unexpected error: {err}");
    }

    #[test]
    fn verify_upload_paths_rejects_cross_tab_escape_symlink_ancestor_and_excess_count() {
        let profile = TempProfileDir::new("escape_and_count");
        let other_tab_dir = profile.0.join(UPLOADS_DIR).join("99");
        std::fs::create_dir_all(&other_tab_dir).expect("create other tab dir");
        let other_file = other_tab_dir.join("secret.txt");
        std::fs::write(&other_file, b"nope").expect("write other file");

        let err = verify_upload_paths(&profile.0, 42, &[other_file.to_string_lossy().into_owned()])
            .expect_err("other tab upload file must be rejected");
        assert!(err.contains("escapes"));

        #[cfg(unix)]
        {
            let real_dir = profile.tab_dir().join("real_slot");
            std::fs::create_dir_all(&real_dir).expect("create real_slot");
            let real_file = real_dir.join("inner.mp4");
            std::fs::write(&real_file, b"mp4").expect("write inner.mp4");
            let link_dir = profile.tab_dir().join("link_slot");
            std::os::unix::fs::symlink(&real_dir, &link_dir).expect("create dir symlink");
            let via_link = link_dir.join("inner.mp4");
            let sym_err =
                verify_upload_paths(&profile.0, 42, &[via_link.to_string_lossy().into_owned()])
                    .expect_err("symlink ancestor inside tab dir must be rejected");
            assert!(sym_err.contains("symlink"), "got: {sym_err}");

            // Symlinked ownership marker must also be rejected fail-closed.
            let marker_path = profile.0.join(UPLOADS_DIR).join(UPLOADS_MARKER);
            let outside_marker = profile.0.join("decoy_marker");
            std::fs::write(&outside_marker, b"decoy").expect("write decoy");
            std::fs::remove_file(&marker_path).expect("remove real marker");
            std::os::unix::fs::symlink(&outside_marker, &marker_path).expect("symlink marker");
            let marker_err =
                verify_upload_paths(&profile.0, 42, &[real_file.to_string_lossy().into_owned()])
                    .expect_err("symlinked ownership marker must be rejected");
            assert!(marker_err.contains("not a regular file"), "got: {marker_err}");
            std::fs::remove_file(&marker_path).expect("remove symlink marker");
            std::fs::write(&marker_path, b"ok\n").expect("restore marker");
        }

        let mut many = Vec::new();
        for i in 0..=MAX_UPLOAD_FILES {
            let f = profile.tab_dir().join(format!("f{i}.txt"));
            std::fs::write(&f, b"x").expect("write small file");
            many.push(f.to_string_lossy().into_owned());
        }
        assert!(verify_upload_paths(&profile.0, 42, &many).is_err());
    }
}
