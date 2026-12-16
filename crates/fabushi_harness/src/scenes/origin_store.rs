//! Persistent loopback origin port & owner-only (`0600`) 128-bit origin token store for
//! [`super::runtime_server::LocalSceneRuntimeServer`].
//!
//! Keeping a deterministic `127.0.0.1:<port>` + stable `/s/<origin_token>/` path prefix across
//! desktop launches allows `WKWebView`'s persistent `WKWebsiteDataStore` to retain and hit its
//! on-disk HTTP cache (`three.module.js`, textures, WASM, sub-JS), JavaScriptCore compiled
//! bytecode cache, and ANGLE/Metal compiled GPU shader cache across app restarts.

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use tokio::net::TcpListener;

use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

use super::runtime_html::is_patchable_session_token;

/// Preferred deterministic loopback start port for the Swipe Feed runtime server (`47301..=47316`).
pub const DEFAULT_SCENE_RUNTIME_PORT_START: u16 = 47301;
/// Preferred deterministic loopback start port for Side-Panel / Floating-Window interactive `.fapp`s.
pub const DEFAULT_INTERACTIVE_FAPP_PORT_START: u16 = 47317;
/// Number of consecutive preferred ports probed before falling back to ephemeral `:0`.
pub const DEFAULT_SCENE_RUNTIME_PORT_SPAN: u16 = 16;

const MAX_ORIGIN_TOKEN_FILE_BYTES: u64 = 128;

/// Returns the canonical owner-private token path (`~/.fabushi/cache/scene_runtime_origin.token`).
pub fn default_scene_origin_token_path() -> Option<PathBuf> {
    BrandConfigPaths::detect()
        .map(|paths| paths.primary_file_for_write("cache/scene_runtime_origin.token"))
}

/// Generates a fresh 128-bit CSPRNG lowercase hex capability token (32 ASCII hex bytes).
pub fn generate_csprng_runtime_token() -> Result<String, String> {
    let mut token_bytes = [0u8; 16];
    getrandom::getrandom(&mut token_bytes)
        .map_err(|e| format!("failed to generate CSPRNG runtime token: {e}"))?;
    Ok(hex::encode(token_bytes))
}

/// Loads an existing 128-bit hex origin token from `path` or atomically generates & persists a new
/// one with strict `0600` owner-only permissions.
///
/// Never follows symlinks when reading and gracefully falls back to the fresh in-memory CSPRNG
/// token if the filesystem is read-only.
pub fn load_or_create_persistent_origin_token(path: &Path) -> Result<String, String> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_file()
        && meta.len() > 0
        && meta.len() <= MAX_ORIGIN_TOKEN_FILE_BYTES
        && let Ok(raw) = fs::read_to_string(path)
    {
        let trimmed = raw.trim();
        if is_patchable_session_token(trimmed) {
            return Ok(trimmed.to_ascii_lowercase());
        }
    }

    let fresh = generate_csprng_runtime_token()?;
    let _ = write_file_atomic(path, fresh.as_bytes(), true);
    Ok(fresh)
}

/// Binds `127.0.0.1` on the first available port in `start_port..(start_port + span)`, falling
/// back cleanly to `127.0.0.1:0` if every preferred port is currently occupied.
pub async fn bind_preferred_loopback_listener(
    start_port: u16,
    span: u16,
) -> Result<TcpListener, String> {
    if start_port > 0 {
        for offset in 0..span {
            let Some(port) = start_port.checked_add(offset) else {
                break;
            };
            if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
                return Ok(listener);
            }
        }
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| format!("failed to bind loopback scene runtime server: {e}"))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn persistent_origin_token_persists_with_0600_and_recovers_from_corruption() {
        let tmp = TempDir::new().expect("tempdir");
        let tok_path = tmp.path().join("scene_runtime_origin.token");

        let first = load_or_create_persistent_origin_token(&tok_path).expect("create token");
        assert!(is_patchable_session_token(&first));
        assert_eq!(first, first.to_ascii_lowercase());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&tok_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "origin token file must be owner-only 0600");
        }

        // Subsequent launch reuses exact same origin token for WebKit cache continuity.
        let second = load_or_create_persistent_origin_token(&tok_path).expect("reload token");
        assert_eq!(second, first);

        // Corrupted file regenerates cleanly with a valid 128-bit CSPRNG token.
        fs::write(&tok_path, b"not-a-hex-token").unwrap();
        let recovered = load_or_create_persistent_origin_token(&tok_path).expect("recover token");
        assert!(is_patchable_session_token(&recovered));
        assert_ne!(recovered, "not-a-hex-token");
        assert_eq!(
            load_or_create_persistent_origin_token(&tok_path).expect("reload recovered"),
            recovered
        );
    }

    #[tokio::test]
    async fn preferred_loopback_listener_binds_deterministically_and_falls_back_when_busy() {
        // Reserve a free ephemeral pair to avoid colliding with any process on the host.
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let base_port = probe.local_addr().unwrap().port();
        drop(probe);

        let first = bind_preferred_loopback_listener(base_port, 4)
            .await
            .expect("bind preferred");
        assert_eq!(first.local_addr().unwrap().port(), base_port);

        // While `base_port` is occupied, a second bind deterministically moves to next free port.
        let second = bind_preferred_loopback_listener(base_port, 4)
            .await
            .expect("bind fallback");
        assert_ne!(second.local_addr().unwrap().port(), base_port);
    }
}
