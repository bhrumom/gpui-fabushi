use crate::error::CliError;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CliSession {
    pub server_url: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub saved_at: String,
}

pub fn resolve_session_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("FABUSHI_CLI_SESSION_PATH") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(fabushi_home) = std::env::var("FABUSHI_HOME") {
        let trimmed = fabushi_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("cli_session.json");
        }
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| ".".to_string());
    PathBuf::from(home)
        .join(".fabushi")
        .join("cli_session.json")
}

/// Strictly loads the saved CLI session, distinguishing a missing file (`Ok(None)`) from
/// permission failures, corrupted JSON, or empty tokens (`Err`).
pub fn try_load_cli_session() -> Result<Option<CliSession>, CliError> {
    try_load_cli_session_from(&resolve_session_path())
}

/// Strictly loads a CLI session from `path`, failing loudly on I/O errors or corrupt JSON
/// instead of silently treating corruption as "logged out".
pub fn try_load_cli_session_from(path: &Path) -> Result<Option<CliSession>, CliError> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(CliError::Execution(format!(
                "Failed to read Fabushi CLI session file '{}': {e}. Remediation: verify file permissions (expected mode 0600), run 'fabushi auth login', or set FABUSHI_CLI_SESSION_PATH.",
                path.display()
            )));
        }
    };
    let parsed: CliSession = serde_json::from_str(&raw).map_err(|e| {
        CliError::Execution(format!(
            "Corrupted Fabushi CLI session file '{}' ({e}). Refusing to silently ignore invalid session JSON. Remediation: remove '{}' or re-authenticate via 'fabushi auth login'.",
            path.display(),
            path.display()
        ))
    })?;
    if parsed.token.trim().is_empty() {
        return Err(CliError::Execution(format!(
            "Fabushi CLI session file '{}' contains an empty authentication token. Remediation: run 'fabushi auth login' or 'fabushi auth logout'.",
            path.display()
        )));
    }
    Ok(Some(parsed))
}

pub fn load_cli_session() -> Option<CliSession> {
    load_cli_session_from(&resolve_session_path())
}

pub fn load_cli_session_from(path: &Path) -> Option<CliSession> {
    try_load_cli_session_from(path).ok().flatten()
}

pub fn save_cli_session(session: &CliSession) -> Result<PathBuf, CliError> {
    let path = resolve_session_path();
    save_cli_session_to(&path, session)?;
    Ok(path)
}

#[cfg(unix)]
fn ensure_session_parent_dir(parent: &Path) -> Result<(), CliError> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let existed = parent.exists();
    if !existed {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(parent).map_err(|e| {
            CliError::Execution(format!(
                "Failed to create Fabushi session directory '{}': {e}. Remediation: check directory permissions or set FABUSHI_CLI_SESSION_PATH.",
                parent.display()
            ))
        })?;
    }

    let meta = fs::metadata(parent).map_err(|e| {
        CliError::Execution(format!(
            "Failed to inspect Fabushi session directory '{}': {e}",
            parent.display()
        ))
    })?;
    if !meta.is_dir() {
        return Err(CliError::Execution(format!(
            "Fabushi session parent path '{}' is not a directory. Remediation: set FABUSHI_CLI_SESSION_PATH to a file inside a writable directory.",
            parent.display()
        )));
    }

    // Enforce 0700 fail-closed on newly created or user-owned non-sticky directories (avoids EPERM on shared sticky dirs like /tmp).
    let is_sticky = (meta.mode() & 0o1000) != 0;
    if !existed || !is_sticky {
        let current_mode = meta.mode() & 0o777;
        if current_mode != 0o700 {
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|e| {
                CliError::Execution(format!(
                    "Failed to enforce 0700 permissions on Fabushi session directory '{}': {e}. Refusing to store auth token in an insecure directory.",
                    parent.display()
                ))
            })?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_session_parent_dir(parent: &Path) -> Result<(), CliError> {
    fs::create_dir_all(parent).map_err(|e| {
        CliError::Execution(format!(
            "Failed to create Fabushi session directory '{}': {e}. Remediation: check directory permissions or set FABUSHI_CLI_SESSION_PATH.",
            parent.display()
        ))
    })
}

fn create_unique_temp_session_file(parent: &Path) -> Result<(PathBuf, File), CliError> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();

    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".cli_session.{pid}.{seq}.tmp"));

        let mut open = OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        match open.open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(CliError::Execution(format!(
                    "Failed to create temporary Fabushi session file in '{}': {e}. Remediation: ensure the directory is writable or set FABUSHI_CLI_SESSION_PATH.",
                    parent.display()
                )));
            }
        }
    }

    Err(CliError::Execution(format!(
        "Exhausted temporary filename attempts while writing Fabushi CLI session in '{}'",
        parent.display()
    )))
}

/// Atomically persists the CLI session token with mode `0600` (from open + fchmod),
/// `fsync` of the temporary file, atomic `rename`, and parent directory `fsync`.
pub fn save_cli_session_to(path: &Path, session: &CliSession) -> Result<(), CliError> {
    if session.token.trim().is_empty() {
        return Err(CliError::Validation(
            "Refusing to persist Fabushi CLI session with an empty authentication token".into(),
        ));
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_session_parent_dir(parent)?;

    let serialized = serde_json::to_string_pretty(session)
        .map_err(|e| CliError::Execution(format!("Failed to serialize Fabushi CLI session: {e}")))?;

    let (tmp_path, mut file) = create_unique_temp_session_file(parent)?;

    let write_res: Result<(), CliError> = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|e| {
                    CliError::Execution(format!(
                        "Failed to enforce 0600 permissions on temporary Fabushi session file '{}': {e}",
                        tmp_path.display()
                    ))
                })?;
        }
        file.write_all(serialized.as_bytes()).map_err(|e| {
            CliError::Execution(format!(
                "Failed to write temporary Fabushi session file '{}': {e}",
                tmp_path.display()
            ))
        })?;
        file.flush().map_err(|e| {
            CliError::Execution(format!(
                "Failed to flush temporary Fabushi session file '{}': {e}",
                tmp_path.display()
            ))
        })?;
        file.sync_all().map_err(|e| {
            CliError::Execution(format!(
                "Failed to fsync temporary Fabushi session file '{}': {e}",
                tmp_path.display()
            ))
        })?;
        Ok(())
    })();

    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CliError::Execution(format!(
            "Failed to atomically rename temporary Fabushi session file '{}' to '{}': {e}",
            tmp_path.display(),
            path.display()
        )));
    }

    #[cfg(unix)]
    {
        if let Ok(dir_file) = File::open(parent) {
            dir_file.sync_all().map_err(|e| {
                CliError::Execution(format!(
                    "Failed to fsync Fabushi session directory '{}' after atomic rename: {e}",
                    parent.display()
                ))
            })?;
        }
    }

    Ok(())
}

pub fn clear_cli_session() -> Result<bool, CliError> {
    clear_cli_session_at(&resolve_session_path())
}

pub fn clear_cli_session_at(path: &Path) -> Result<bool, CliError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(CliError::Execution(format!(
            "Failed to remove Fabushi CLI session file '{}': {e}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_session(token: &str) -> CliSession {
        CliSession {
            server_url: "http://127.0.0.1:18080".into(),
            token: token.into(),
            user_id: Some(42),
            username: Some("alice".into()),
            session_id: Some("sess_1".into()),
            device_id: Some("dev_1".into()),
            saved_at: "2026-12-05T00:00:00Z".into(),
        }
    }

    #[test]
    fn test_cli_session_roundtrip_and_permissions() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested").join("cli_session.json");
        let sess = sample_session("tok_secret_123");

        save_cli_session_to(&path, &sess).unwrap();
        let loaded = try_load_cli_session_from(&path).unwrap().unwrap();
        assert_eq!(loaded, sess);
        assert_eq!(load_cli_session_from(&path), Some(sess));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        // Verify no orphan .tmp files remain after atomic save
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        assert!(clear_cli_session_at(&path).unwrap());
        assert_eq!(try_load_cli_session_from(&path).unwrap(), None);
        assert!(load_cli_session_from(&path).is_none());
        assert!(!clear_cli_session_at(&path).unwrap());
    }

    #[test]
    fn test_corrupt_json_and_empty_token_fail_loudly_instead_of_silent_none() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("cli_session.json");

        // Missing file -> Ok(None)
        assert_eq!(try_load_cli_session_from(&path).unwrap(), None);

        // Corrupt JSON -> Err with actionable remediation
        fs::write(&path, "{truncated-json").unwrap();
        let err = try_load_cli_session_from(&path).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Corrupted Fabushi CLI session file"), "{msg}");
        assert!(msg.contains("fabushi auth login"), "{msg}");

        // Empty token -> Err
        let empty_tok_json = serde_json::to_string(&sample_session("   ")).unwrap();
        fs::write(&path, empty_tok_json).unwrap();
        let err2 = try_load_cli_session_from(&path).unwrap_err();
        assert!(err2.to_string().contains("empty authentication token"));

        // Saving empty token fails fast
        assert!(save_cli_session_to(&path, &sample_session("")).is_err());
    }

    #[test]
    fn test_concurrent_atomic_saves_never_corrupt_or_truncate_session() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("atomic").join("cli_session.json");
        save_cli_session_to(&path, &sample_session("tok_init")).unwrap();

        std::thread::scope(|s| {
            for t in 0..4 {
                let p = path.clone();
                s.spawn(move || {
                    for i in 0..20 {
                        let tok = format!("tok_t{t}_{i}");
                        save_cli_session_to(&p, &sample_session(&tok)).unwrap();
                        let read_back = try_load_cli_session_from(&p)
                            .expect("concurrent reader must never see partial/corrupt JSON")
                            .expect("session file must never vanish");
                        assert!(read_back.token.starts_with("tok_"));
                    }
                });
            }
        });
    }
}
